"""Attestations and the append-only attestation log.

An attestation is a JSON record of one verification run. It is sealed with the SHA-256 of its
canonical form, and appended to a log in which every record names the digest of the one before
it. Anyone who saved an earlier head digest can tell whether a later log still builds on it.
The head is not yet signed or timestamped by a third party (docs/ATTESTATION.md).
"""
from __future__ import annotations
import json, os

from . import hashing

GENESIS = "0" * 64


def seal(att: dict) -> dict:
    body = {k: v for k, v in att.items() if k != "attestation_sha256"}
    out = dict(body)
    out["attestation_sha256"] = hashing.digest_of(body)
    return out


def check_seal(att: dict) -> bool:
    return att.get("attestation_sha256") == hashing.digest_of({k: v for k, v in att.items() if k != "attestation_sha256"})


def _parse(text: str):
    return [json.loads(line) for line in text.splitlines() if line.strip()]


def records(path: str):
    """Every record of a log file, in order. A missing file is an empty log."""
    if not os.path.exists(path):
        return []
    with open(path, encoding="utf-8") as f:
        return _parse(f.read())


def _check(recs):
    """(ok, records checked, head digest) for a list of records."""
    prev, n = GENESIS, 0
    for rec in recs:
        n += 1
        att = rec.get("attestation") if isinstance(rec, dict) else None
        if not isinstance(att, dict) or rec.get("seq") != n or rec.get("prev") != prev or not check_seal(att):
            return False, n, prev
        if rec.get("entry_sha256") != hashing.digest_of({"seq": n, "prev": prev, "attestation_sha256": att["attestation_sha256"]}):
            return False, n, prev
        prev = rec["entry_sha256"]
    return True, n, prev


def append(path: str, att: dict) -> dict:
    """Append one sealed attestation. The file is locked for the read, the check and the write, and the
    existing chain is verified first: two runners cannot both write record n, and nobody extends a broken log."""
    if not check_seal(att):
        raise ValueError("attestation seal does not match its content")
    fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        try:
            import fcntl
            fcntl.flock(fd, fcntl.LOCK_EX)
        except ImportError:        # no flock on this platform: single-writer use only
            pass
        with os.fdopen(os.dup(fd), "r", encoding="utf-8") as f:
            f.seek(0)
            text = f.read()
        if text and not text.endswith("\n"):
            raise ValueError("attestation log %s ends in a partial line; repair it before appending" % path)
        ok, n, head = _check(_parse(text))
        if not ok:
            raise ValueError("attestation log %s does not verify at record %d; refusing to append to it" % (path, n))
        rec = {"seq": n + 1, "prev": head, "attestation": att}
        rec["entry_sha256"] = hashing.digest_of({"seq": rec["seq"], "prev": head, "attestation_sha256": att["attestation_sha256"]})
        os.write(fd, (json.dumps(rec, ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8"))
        os.fsync(fd)
        return rec
    finally:
        os.close(fd)


def verify_log(path: str):
    try:
        return _check(records(path))
    except ValueError:              # a line that is not JSON
        return False, 0, GENESIS


def _replay(att: dict) -> str:
    c = att.get("claim", {})
    if c.get("replay"):
        return c["replay"]
    for s in att.get("run", {}).get("stages", []):       # records written before the field existed
        if s.get("stage") == "replay":
            return "pass" if s.get("ok") else "fail"
    return "not run"


def summary(att: dict) -> dict:
    """The compact form shown on entry pages and stored in the registry database."""
    c, e, r = att["claim"], att.get("environment", {}), att.get("run", {})
    return {"entry": att["subject"]["entry"], "result": c["result"], "level": c["level"], "polarity": c.get("polarity", "none"),
            "axioms": c.get("axioms", []), "reason": c.get("reason", ""), "replay": _replay(att), "toolchain": e.get("toolchain", ""),
            "mathlib": (e.get("deps") or {}).get("mathlib", "")[:12], "env": e.get("env_sha256", "")[:12],
            "verifier": e.get("verifier", ""), "at": r.get("started_at", ""), "wall_s": r.get("wall_s", 0),
            "cpu_s": round(sum(s.get("cpu_s", 0) for s in r.get("stages", [])), 1),
            "rss_mb": max([s.get("max_rss_mb", 0) for s in r.get("stages", [])] or [0]),
            "sandbox": r.get("sandbox", ""), "runner": r.get("runner", ""), "sha": att["attestation_sha256"]}


def verdict(att: dict, uid: str, sid: str = "") -> dict:
    """The document a runner writes to `verdicts/<sid>` for a submission made on the site.

    The page shows a verdict only when `uid`, `psha` and `ssha` equal the submission's, so a verdict cannot
    be attached to another person's submission or to the same proof sent against another statement.
    """
    s = summary(att)
    s.update(uid=uid, sid=sid, psha=att["subject"].get("proof_sha256", ""), ssha=att["subject"].get("statement_sha256", ""))
    return s
