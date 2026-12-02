"""Content addressing. Everything in QED is named by what it is, not where it lives."""
from __future__ import annotations
import hashlib, json, re


def sha256_bytes(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def sha256_text(s: str) -> str:
    return sha256_bytes(s.encode("utf-8"))


def normalize_statement(lean: str) -> str:
    """Whitespace-insensitive form of a statement, so reformatting does not mint a new statement id."""
    return re.sub(r"\s+", " ", lean).strip()


def statement_digest(lean: str) -> str:
    return sha256_text(normalize_statement(lean))


def proof_key(digest: str) -> str:
    return "p-" + digest[:12]


def statement_key(digest: str) -> str:
    return "s-" + digest[:12]


def canonical_json(obj) -> bytes:
    """RFC 8785-style canonical form (sorted keys, no insignificant whitespace, UTF-8)."""
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


def digest_of(obj) -> str:
    return sha256_bytes(canonical_json(obj))
