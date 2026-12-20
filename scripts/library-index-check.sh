#!/usr/bin/env bash
# Checks qed-index (deploy/lean/index/QedIndex.lean) on the library index fixture, with qed-index on
# PATH and Lean v4.33.1 the toolchain `lean` runs: it compiles the fixture's two modules, indexes
# them, and checks what ADR 0057's Work 2 asks of the index (docs/library-index.md). With
# qed-verify on PATH it also reads the output with QED's bounded reader. Run by
# .github/workflows/library-index.yaml.
#
#   scripts/library-index-check.sh DIR
set -euo pipefail
[[ $# == 1 ]] || { echo "usage: scripts/library-index-check.sh DIR" >&2; exit 2; }
dir=$1
here=$(cd "$(dirname "$0")" && pwd)
src="$here/../crates/qed-verify/tests/fixtures/library-index"
mkdir -p "$dir/lib/QedIx"

for module in Base Uses; do
  (cd "$src" && LEAN_PATH="$dir/lib" lean -o "$dir/lib/QedIx/$module.olean" "QedIx/$module.lean")
done
LEAN_PATH="$dir/lib" qed-index "$dir/index.ndjson" QedIx.Base QedIx.Uses
echo "index: $(wc -l <"$dir/index.ndjson") lines, $(wc -c <"$dir/index.ndjson") bytes"
cat "$dir/index.ndjson"

python3 - "$dir/index.ndjson" "$src" <<'PY'
import json, pathlib, re, sys

lines = [json.loads(l) for l in open(sys.argv[1], encoding="utf-8")]
src = pathlib.Path(sys.argv[2])
meta = lines[0]["meta"]
assert meta["format"] == "qed.library-index/v1", meta
assert meta["lean"]["githash"] == "819816b2e0a3bf405af45ae5c7af2491d8f5bee6", meta
modules, current = {}, None
for l in lines[1:]:
    (kind, body), = l.items()
    if kind == "module":
        current = {"module": body, "decls": {}, "syntax": [], "end": None}
        modules[body["name"]] = current
    elif kind == "decl":
        current["decls"][body["name"]] = body
    elif kind == "syntax":
        current["syntax"].append(body)
    elif kind == "end":
        current["end"] = body
    else:
        raise AssertionError(f"unknown line {kind}")
assert list(modules) == ["QedIx.Base", "QedIx.Uses"], list(modules)

# The module graph equals the imports the sources declare, after Lean's implicit Init.
for name, m in modules.items():
    source = (src / (name.replace(".", "/") + ".lean")).read_text(encoding="utf-8")
    declared = re.findall(r"^import\s+(\S+)", source, re.M)
    assert m["module"]["imports"] == ["Init"] + declared, (name, m["module"]["imports"])
    end = m["end"]
    left = end["left_out"]
    total = end["declarations"] + left["internal"] + left["auxiliary"] + left["sorry"]
    assert total == m["module"]["constants"], (name, end, m["module"]["constants"])
    assert end["declarations"] == len(m["decls"]) and end["syntax"] == len(m["syntax"]), end

base, uses = modules["QedIx.Base"]["decls"], modules["QedIx.Uses"]["decls"]
# Auxiliary, private and sorry constants are left out.
for gone in ["QedIx.Box.mk", "QedIx.Box.rec", "QedIx.Box.casesOn", "QedIx.Pointed.mk",
             "QedIx.Box.ctorIdx"]:
    assert gone not in base, gone
assert not any("hidden" in n for n in base), list(base)
assert not any(n.startswith("QedIx.byMatch.match_") for n in uses), list(uses)
assert "QedIx.open_problem" not in uses and "QedIx.rests_on_open" not in uses, list(uses)
assert modules["QedIx.Uses"]["end"]["left_out"]["sorry"] == 2, modules["QedIx.Uses"]["end"]
for d in list(base.values()) + list(uses.values()):
    assert "sorryAx" not in d["axioms"], d
# An axiom beyond the standard three is kept and marks what rests on it.
assert uses["QedIx.uses_extra"]["axioms"] == ["QedIx.extra"], uses["QedIx.uses_extra"]
assert uses["QedIx.extra"]["kind"] == "axiom", uses["QedIx.extra"]
# Keys, by Lean's reducible unfolding.
def conclusion(d):
    return d["conclusion"]["keys"]
assert conclusion(base["QedIx.two_le_of_ge"]) == ["c2:LE.le", "n2", "*"], base["QedIx.two_le_of_ge"]
assert conclusion(base["QedIx.ge_two"]) == ["c2:LE.le", "n2", "*"], base["QedIx.ge_two"]
assert conclusion(base["QedIx.ne_of_lt'"])[0] == "c1:Not", base["QedIx.ne_of_lt'"]
eq = base["QedIx.double_eq"]
assert eq["relation"] == "eq" and eq["lhs"]["keys"] == ["c1:QedIx.double", "*"], eq
assert eq["lhs"]["head"] == "QedIx.double" and eq["explicit_binders"] == 1, eq
assert base["QedIx.iff_self'"]["relation"] == "iff", base["QedIx.iff_self'"]
assert base["QedIx.two_le_of_ge"]["explicit_hypotheses"] == 1, base["QedIx.two_le_of_ge"]
# Attributes.
assert base["QedIx.double_zero"]["simp"] is True, base["QedIx.double_zero"]
assert base["QedIx.double_eq"]["simp"] is False, base["QedIx.double_eq"]
assert base["QedIx.double_eq_old"]["deprecated"] == {"replacement": "QedIx.double_eq"}
inst = base["QedIx.instPointedNat"]["instance"]
assert inst == {"class": "QedIx.Pointed", "priority": 50}, inst
# What a proof cites gives the use counts.
assert "QedIx.double_eq" in uses["QedIx.double_two"]["cites"], uses["QedIx.double_two"]
assert "QedIx.le_double" in uses["QedIx.le_double_add"]["cites"], uses["QedIx.le_double_add"]
# Printed type and signature.
# Lean prints with the module's own notation.
assert base["QedIx.double_eq"]["type"] == "∀ (n : Nat), ⟪n⟫ = 2 * n", base["QedIx.double_eq"]
assert base["QedIx.double_eq"]["signature"].startswith("QedIx.double_eq (n : Nat)"), base["QedIx.double_eq"]
# Syntax: the tactic and the notation, with their tokens.
syntax = {s["name"]: s for s in modules["QedIx.Base"]["syntax"]}
assert syntax["QedIx.qedixTac"]["category"] == "tactic", syntax
assert syntax["QedIx.qedixTac"]["tokens"] == ["qedix_trivial"], syntax
assert any(s["category"] == "term" and "⟪" in s["tokens"] for s in syntax.values()), syntax
print("library index fixture: ok")
PY

if command -v qed-verify >/dev/null; then
  qed-verify library-index read --index "$dir/index.ndjson" \
    --githash 819816b2e0a3bf405af45ae5c7af2491d8f5bee6 QedIx.Base QedIx.Uses
fi
