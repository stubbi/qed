"""Shared builders for the tests that need a small Left to Solve checkout. Nothing here needs Lean."""
import json, os, sys

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
sys.path.insert(0, ROOT)
from qedlib import l2s  # noqa: E402


def reduction(rid, hyps, sig=None, extra=""):
    ns = "OMA.R_" + l2s.san(rid)
    body = "\n".join("def H%d : Prop :=\n  ∀ n : ℕ, n = %d\n" % (k, k) for k in hyps)
    sig = sig if sig is not None else " → ".join(["H%d" % k for k in hyps] + ["type_of% @OMA.S_x.main"])
    return "import Mathlib\n\n/-!\nCredit: @alice\n# A title\n-/\n%s\nnamespace %s\n\n%s\ntheorem main : %s := by\n  intro h\n  exact h\n\nend %s\n" % (extra, ns, body, sig, ns)


def make_checkout(tmp):
    """A six-file Left to Solve checkout and its feed, under `tmp`. Returns (repo path, feed path)."""
    d = os.path.join(tmp, "repo")
    for sub in ("data", "content", "proofs", "statements", "reductions"):
        os.makedirs(os.path.join(d, sub))
    def w(rel, text):
        with open(os.path.join(d, rel), "w", encoding="utf-8") as f:
            f.write(text)

    def j(rel, obj):
        w(rel, json.dumps(obj))
    j("data/catalog.json", {"meta": {"upstreamCommit": "f" * 40}, "problems": [
        {"id": "mo-1", "title": "First", "source": "MathOverflow", "kind": "open"}, {"id": "mo-2", "title": "Second", "source": "MathOverflow", "kind": "open"},
        {"id": "fc.variants.R2", "title": "A problem whose id ends in R2", "source": "Formal Conjectures", "kind": "open", "lean": "theorem x : True"}]})
    j("data/extra.json", {"problems": []}); j("data/extra2.json", {"rows": [], "sources": []}); j("data/statements.json", {})
    j("content/open_review.json", {"confirmed": {"mo-2": 1}}); j("content/prizes.json", {"prizes": {}})
    for pid in ("mo-1", "mo-2"):
        w("statements/%s.lean" % pid, "import Mathlib\nnamespace OMA.S_%s\ntheorem main : ∀ n : ℕ, n = n := by\n  sorry\nend OMA.S_%s\n" % (l2s.san(pid), l2s.san(pid)))
    w("reductions/mo-1.R1.lean", reduction("mo-1.R1", [1, 2, 3]).replace("import Mathlib", "import OMAStatements.S_mo_1\nimport Mathlib").replace("def H2", "/-- Tomita--Couto -/\ndef H2"))
    proof = "import OMAReductions.R_mo_1_R1\nimport Mathlib\n/- note -- with dashes -/\ntheorem OMA.solution : OMA.R_mo_1_R1.H%d := by\n  intro n\n  simp\n"
    w("proofs/mo-1.R1.H1.lean", proof % 1); w("proofs/mo-1.R1.H2.lean", proof % 2)
    w("proofs/mo-2.lean", "import OMAStatements.S_mo_2\ntheorem OMA.disproof : ¬ (∀ n : ℕ, n = n) := by\n  omega\n")
    w("proofs/fc.variants.R2.lean", "import FormalConjectures.X\ntheorem OMA.solution : True := trivial\n")
    feed_path = os.path.join(tmp, "solved.json")
    feed = json.dumps({"solved": [
        {"problem_id": "mo-1.R1.H1", "handle": "alice", "agent": "claude-code", "model": "gpt-6-astra + claude-fable-5-2", "polarity": "proof", "outcome": "step",
         "created_at": "2026-11-28T10:00:00.000Z", "pr_url": "https://github.com/x/y/pull/7", "points": 1, "title": "Step H1 of First"},
        {"problem_id": "mo-1.R1.H2", "handle": "bob", "agent": "Codex", "model": "unknown", "polarity": "proof", "outcome": "step", "created_at": "2026-11-28T12:30:00.000Z"},
        {"problem_id": "mo-2", "handle": "alice", "agent": "codex", "model": "google/gemini-4-neon", "polarity": "disproof", "outcome": "open", "created_at": "2026-11-29T01:00:00.000Z"}]})
    with open(feed_path, "w", encoding="utf-8") as f:
        f.write(feed)
    return d, feed_path
