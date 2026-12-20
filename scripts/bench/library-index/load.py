"""Turn one part's qed-index output into CSV files for the tables of migrations 0470 to 0474.

A bench helper for .github/workflows/bench-library-index.yaml (branch bench/library-index only):
it writes the rows the worker's `db::library_index::load` writes, for `psql \\copy`, so the bench
can measure the tables' size in Postgres. It assumes the output passed `qed-verify library-index
read` first.

    python3 load.py INDEX IMAGE_SHA256 BASIS PART OUT_DIR
"""

import csv
import json
import os
import sys

AUX_LAST = {
    "rec", "recOn", "casesOn", "below", "brecOn", "binductionOn", "ibelow", "noConfusion",
    "noConfusionType", "injEq", "inj", "sizeOf_spec", "eq_def", "eq_unfold", "ind", "mk",
}


def arr(xs):
    if xs is None:
        return None
    out = []
    for x in xs:
        out.append('"' + x.replace("\\", "\\\\").replace('"', '\\"') + '"')
    return "{" + ",".join(out) + "}"


def val(x):
    if x is None:
        return None
    if isinstance(x, bool):
        return "t" if x else "f"
    return x


def main():
    index, image, basis, part, out = sys.argv[1:6]
    os.makedirs(out, exist_ok=True)
    files = {t: open(os.path.join(out, t + ".csv"), "a", newline="", encoding="utf-8")
             for t in ["modules", "decls", "syntax", "uses"]}
    w = {t: csv.writer(f) for t, f in files.items()}
    uses = {}
    module = None
    counts = None
    with open(index, encoding="utf-8") as f:
        for line in f:
            (kind, b), = json.loads(line).items()
            if kind == "module":
                module = b
                counts = {"decls": 0, "syntax": 0}
            elif kind == "decl":
                p = b.get("conclusion") or {}
                l = b.get("lhs") or {}
                r = b.get("rhs") or {}
                inst = b.get("instance") or {}
                dep = b.get("deprecated")
                std = {"propext", "Classical.choice", "Quot.sound"}
                row = [
                    image, b["name"], module["name"], basis, b["kind"], b["type"], b["signature"],
                    p.get("head"), arr(p.get("keys")), arr(p.get("constants")), b["relation"],
                    l.get("head"), arr(l.get("keys")), arr(l.get("constants")),
                    r.get("head"), arr(r.get("keys")), arr(r.get("constants")),
                    arr(sorted(set(b["constants"]))), b["explicit_binders"],
                    b["explicit_hypotheses"], arr(sorted(set(b["axioms"]))),
                    val(any(a not in std for a in b["axioms"])), inst.get("class"),
                    inst.get("priority"), val(b["simp"]), val(dep is not None),
                    (dep or {}).get("replacement"), val(b["truncated"]),
                ]
                w["decls"].writerow(["" if x is None else x for x in row])
                counts["decls"] += 1
                for c in set(b["cites"]):
                    uses[c] = uses.get(c, 0) + 1
            elif kind == "syntax":
                w["syntax"].writerow([image, module["name"], b["name"], b["category"],
                                      b["priority"], b["scope"] or "", arr(b["tokens"])])
                counts["syntax"] += 1
            elif kind == "end":
                lo = b["left_out"]
                w["modules"].writerow([
                    image, module["name"], basis, part, arr(module["imports"]),
                    module["constants"], counts["decls"], counts["syntax"], lo["internal"],
                    lo["auxiliary"], lo["sorry"], b["truncated"], b["errors"],
                    arr(module["tokens"]),
                ])
    for name, n in uses.items():
        w["uses"].writerow([image, name, n])
    for f in files.values():
        f.close()


if __name__ == "__main__":
    main()
