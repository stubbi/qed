#!/usr/bin/env python3
"""Check a built site/data directory against itself and, optionally, against the upstream checkout.

  python3 -I tools/check_data.py [--site site] [--repo CHECKOUT] [--log attestations/log.jsonl]

Without --repo: every file the manifest names exists and has the content its name says; counts in
meta.json equal what the rows hold; every detail record carries its index row (`r`) and problem (`rt`);
trees, levels and attestation shards are keyed correctly; boot.js equals meta.json and the manifest.

With --repo (read only, nothing in it is executed): the number of hypotheses of every reduction and
"closed by reduction" are recomputed from the reduction files by code that shares nothing with the
importer (its own comment scanner, its own reading of `theorem main`, a bottom-up fixpoint instead of
a recursive walk), and compared with the published trees and problem rows.

Exit status 0 when nothing is wrong. Prints one line per check.
"""
import argparse, collections, hashlib, json, os, re, sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
sys.path.insert(0, ROOT)

PROBLEMS = []


def check(name, bad, detail=""):
    bad = list(bad) if not isinstance(bad, (int, bool)) else bad
    n = bad if isinstance(bad, int) and not isinstance(bad, bool) else (len(bad) if isinstance(bad, list) else int(bool(bad)))
    print("%-4s %s%s" % ("ok" if not n else "FAIL", name, "" if not n else "  [%d] %s" % (n, detail or (bad[:4] if isinstance(bad, list) else ""))))
    if n:
        PROBLEMS.append(name)


def load(site, rel):
    with open(os.path.join(site, rel), encoding="utf-8") as f:
        return json.load(f)


def read(path):
    with open(path, "rb") as f:
        return f.read()


def sha8(path):
    return hashlib.sha256(read(path)).hexdigest()[:8]


# ---- an independent reading of reduction files -----------------------------------------------------
def strip(text):
    """Character-level scanner: nested block comments, line comments, strings, the two quote character literals."""
    out, i, n, depth = [], 0, len(text), 0
    while i < n:
        two = text[i:i + 2]
        if depth:
            if two == "/-":
                depth += 1; i += 2
            elif two == "-/":
                depth -= 1; i += 2
            else:
                if text[i] == "\n":
                    out.append("\n")
                i += 1
        elif two == "/-":
            depth = 1; i += 2
        elif two == "--":
            j = text.find("\n", i); i = n if j < 0 else j
        elif text[i] == "'" and text[i:i + 3] == "'\"'":
            out.append("'\"'"); i += 3
        elif text[i] == "'" and text[i:i + 4] == "'\\\"'":
            out.append("'\\\"'"); i += 4
        elif text[i] == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            if j >= n:
                out.append('"'); i += 1
            else:
                out.append('""' + "\n" * text.count("\n", i, j)); i = j + 1
        else:
            out.append(text[i]); i += 1
    return "".join(out)


def hypotheses(rid, text):
    """Number of hypotheses of a reduction file, or 0 when its shape is not the expected one."""
    ns = "OMA.R_" + re.sub(r"[^A-Za-z0-9]", "_", rid)
    lines = strip(text).replace("\r", "").split("\n")
    inside, defs, mains = False, [], []
    for no, line in enumerate(lines):
        s = line.strip()
        if s == "namespace " + ns:
            inside = True
        elif s == "end " + ns:
            inside = False
        elif inside:
            words = s.split()
            while words and words[0] in ("private", "protected", "noncomputable"):
                words = words[1:]
            if len(words) >= 2 and words[0] in ("def", "abbrev") and re.fullmatch(r"H\d+", words[1].split(":")[0]):
                defs.append(int(words[1].split(":")[0][1:]))
            if len(words) >= 2 and words[0] in ("theorem", "lemma") and words[1].split(":")[0] == "main":
                mains.append(no)
    if len(mains) != 1 or sorted(defs) != list(range(1, len(defs) + 1)):
        return 0
    sig = " ".join(lines[mains[0]:]).split(":=")[0]
    sig = sig[sig.index("main") + 4:].strip()
    if not sig.startswith(":"):
        return 0
    parts = [p.strip() for p in sig[1:].split("→")]
    k = 0
    while k < len(parts) - 1 and parts[k] == "H%d" % (k + 1):
        k += 1
    rest = " → ".join(parts[k:])
    if k != len(defs) or re.search(r"(?<![A-Za-z0-9_'.])H\d+(?![A-Za-z0-9_'])", rest):
        return 0
    return k


def fixpoint(proved, reductions):
    """Closed nodes, bottom up: start from the proved ones; a node joins when one of its reductions has
    n >= 1 hypotheses that are all closed. Repeat until nothing changes."""
    closed = set(proved)
    parent = {r: re.match(r"^(.*)\.R\d+$", r).group(1) for r in reductions}
    changed = True
    while changed:
        changed = False
        for r, n in reductions.items():
            if n >= 1 and parent[r] not in closed and all("%s.H%d" % (r, k) in closed for k in range(1, n + 1)):
                closed.add(parent[r]); changed = True
    return closed


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--site", default=os.path.join(ROOT, "site"))
    ap.add_argument("--repo", default=None)
    ap.add_argument("--log", default=None)
    a = ap.parse_args(argv)
    site = os.path.abspath(a.site)
    meta = load(site, "data/meta.json")
    MF = load(site, "data/manifest.json")
    C = meta["counts"]

    # ---- manifest and files ----
    named = [v for v in MF["files"].values() if v] + MF["detail"]["names"] + MF["tree"]["names"] + list(MF["tree"]["big"].values()) + list(MF["att"].values())
    check("every file the manifest names exists", [p for p in named if not os.path.isfile(os.path.join(site, p))])
    check("every content-named file has the content its name says", [p for p in named if os.path.isfile(os.path.join(site, p)) and p.split(".")[-2] != sha8(os.path.join(site, p))])
    check("manifest has 256 detail names and 64 tree names", len(MF["detail"]["names"]) != 256 or len(MF["tree"]["names"]) != 64 or meta["shards"] != {"detail": 256, "tree": 64})
    boot = read(os.path.join(site, "js", "boot.js")).decode("utf-8")
    B = json.loads(boot[len("window.QED_BOOT = "):boot.rindex(";")])
    check("boot.js holds this meta.json and this manifest", B["meta"] != meta or B["manifest"] != MF)
    check("boot.js keys are meta, policy, manifest, att, example", sorted(B) != ["att", "example", "manifest", "meta", "policy"])
    check("boot.js inlines at most 50 runs", len(B["att"]["latest"]) > 50)

    E = load(site, MF["files"]["entries"])
    R = load(site, MF["files"]["roots"])
    by_key = {e[0]: e for e in E}
    by_pid = {e[1]: e for e in E}
    rkeys = {r[13]: r for r in R}
    rid_i = {r[0]: i for i, r in enumerate(R)}

    # ---- counts ----
    check("entries: row count, 19 columns, unique keys and ids", len(E) != C["entries"] or any(len(e) != 19 for e in E) or len(by_key) != len(E) or len(by_pid) != len(E))
    check("roots: row count, 15 columns, unique ids and keys", len(R) != C["roots"] or any(len(r) != 15 for r in R) or len(rkeys) != len(R) or len(rid_i) != len(R))
    check("root key is r- + first 10 hex of SHA-256 of the id", [r[0] for r in R if r[13] != "r-" + hashlib.sha256(r[0].encode()).hexdigest()[:10]])
    whole = [e for e in E if e[17] == 0]
    check("counts.whole + counts.steps == entries", len(whole) != C["whole"] or C["whole"] + C["steps"] != len(E))
    check("counts.proofs / disproofs", sum(1 for e in E if e[4] == 0) != C["proofs"] or sum(1 for e in E if e[4] == 1) != C["disproofs"])
    oc = collections.Counter(meta["outcomes"][e[3]] for e in E)
    check("counts.by_outcome", dict(oc) != C["by_outcome"])
    check("counts.lint_ok, full_source, bytes", sum(e[16] & 1 for e in E) != C["lint_ok"] or sum(1 for e in E if not e[16] & 32) != C["full_source"] or sum(e[12] for e in E) != C["bytes"])
    check("counts.needs_formal_conjectures == rows with flag 128", sum(1 for e in E if e[16] & 128) != C["needs_formal_conjectures"] or C["mathlib_only"] + C["needs_formal_conjectures"] != len(E))
    n_of = collections.Counter(e[11] for e in E)
    check("roots.n == number of entries of the root", [r[0] for i, r in enumerate(R) if r[8] != n_of[i]])
    check("every root has at least one entry", [r[0] for i, r in enumerate(R) if not n_of[i]])
    direct = {e[1]: e for e in whole}
    check("roots.direct and direct_polarity", [r[0] for r in R if (r[9] or None) != (direct[r[0]][0] if r[0] in direct else None) or r[14] != (direct[r[0]][4] if r[0] in direct else -1)])
    check("whole entries are exactly the entries whose id is a root id", [e[1] for e in whole if e[1] not in rid_i] + [e[1] for e in E if e[17] and e[1] in rid_i])
    check("an entry's root id is a prefix of its id", [e[1] for e in E if not (e[1] == R[e[11]][0] or e[1].startswith(R[e[11]][0] + ".R"))])
    proved = sum(1 for r in R if r[14] == 0); disproved = sum(1 for r in R if r[14] == 1); closed_n = sum(r[11] for r in R)
    check("counts.roots_proved / disproved / closed_by_reduction / steps_only",
          (proved, disproved, closed_n, len(R) - proved - disproved - closed_n) != (C["roots_proved"], C["roots_disproved"], C["roots_closed_by_reduction"], C["roots_steps_only"]))
    check("a root with a direct file is not also closed by reduction", [r[0] for r in R if r[9] and r[11]])
    check("counts.reductions == sum of roots.reductions", sum(r[10] for r in R) != C["reductions"])

    # ---- home ----
    H = meta["home"]
    top = sorted(E, key=lambda e: -e[9])[:len(H["newest"])]
    check("home.newest are the newest rows", [[e[0], e[1], e[2], e[3], e[4], meta["people"][e[5]] if e[5] >= 0 else "", e[9], e[16] & 1] for e in top] != H["newest"] or len(H["newest"]) != min(6, len(E)))
    ts = [e[9] for e in E if e[9]]
    hh = [0] * len(H["hours"]["n"])
    for t in ts:
        hh[(t // 3600 - H["hours"]["t0"]) // H["hours"]["step"]] += 1
    check("home.hours", hh != H["hours"]["n"] or H["hours"]["with_ts"] != len(ts) or len(hh) > 120)
    vend = collections.Counter(meta["model_vendor"][e[7]] for e in E)
    check("home.vendors", sorted(map(tuple, H["vendors"])) != sorted(vend.items()) or sum(v for _, v in H["vendors"]) != len(E))
    srcs = collections.Counter(meta["sources"][R[e[11]][2]] for e in E)
    check("home.sources (top 7)", [list(x) for x in srcs.most_common(7)] != H["sources"])
    check("one vendor per model label", len(meta["models"]) != len(meta["model_vendor"]) or len(set(meta["models"])) != len(meta["models"]))

    # ---- detail shards ----
    seen, bad = set(), collections.Counter()
    for b, rel in enumerate(MF["detail"]["names"]):
        for key, d in load(site, rel).items():
            seen.add(key)
            e = by_key.get(key)
            if e is None or key != "p-" + d["sha"][:12] or int(d["sha"][:2], 16) != b:
                bad["wrong shard or key"] += 1; continue
            r, rt = d.get("r"), d.get("rt")
            if not isinstance(r, list) or not isinstance(rt, list):
                bad["no r or rt"] += 1; continue
            want = [e[1], e[2], e[3], e[4], meta["people"][e[5]] if e[5] >= 0 else "", e[5], meta["agents"][e[6]], meta["models"][e[7]]] + e[8:]
            if r != want:
                bad["r differs from the index row"] += 1
            root = R[e[11]]
            if rt != [root[0], root[1], meta["sources"][root[2]], root[4], root[13]]:
                bad["rt differs from the root row"] += 1
            if ("src" in d) == ("tail" in d) or ("src" in d) != (not e[16] & 32):
                bad["src/tail"] += 1
            if "port" in d and d["port"] not in by_key:
                bad["port"] += 1
    check("detail: every entry once, in the shard of its first SHA-256 byte, with r and rt equal to the index", (len(seen) != len(E)) or sum(bad.values()), dict(bad) or "missing %d" % (len(E) - len(seen)))

    # ---- trees ----
    trees, tbad = {}, collections.Counter()
    for s, rel in enumerate(MF["tree"]["names"]):
        for rid, t in load(site, rel).items():
            if rid not in rid_i or int(R[rid_i[rid]][13][2:4], 16) * 64 // 256 != s:
                tbad["wrong shard or unknown root"] += 1; continue
            if "$big" in t:
                if t["$big"] != R[rid_i[rid]][13] or t["$big"] not in MF["tree"]["big"]:
                    tbad["$big"] += 1; continue
                t = load(site, MF["tree"]["big"][t["$big"]])
            trees[rid] = t
    check("trees: keyed by the problem key, large ones in their own file", sum(tbad.values()), dict(tbad))
    check("trees: no shard entry larger than the limit", [rel for rel in MF["tree"]["names"] if any(len(json.dumps(t, ensure_ascii=False, separators=(",", ":")).encode()) > meta["limits"]["big_tree_bytes"] for t in load(site, rel).values())])
    check("roots.reductions == size of the root's tree", [r[0] for r in R if r[10] != len(trees.get(r[0], {}))])
    hb = collections.Counter()
    for rid, t in trees.items():
        for red, x in t.items():
            if len(x["h"]) != x["n"]:
                hb["n != len(h)"] += 1
            for k, h in enumerate(x["h"]):
                hid = "%s.H%d" % (red, k + 1)
                e = by_pid.get(hid)
                if (h[1] or None) != (e[0] if e else None) or h[4] != (e[4] if e else -1):
                    hb["proof link"] += 1
                if not h[0] or len(h[0]) > meta["limits"]["hypothesis_chars"] or (h[3] and len(h[0]) != meta["limits"]["hypothesis_chars"]):
                    hb["text"] += 1
    check("trees: hypothesis rows [text, proof key, closed, cut, polarity]", sum(hb.values()), dict(hb))
    published_n = {red: x["n"] for t in trees.values() for red, x in t.items()}
    closed = fixpoint({e[1] for e in E if e[4] == 0}, published_n)
    check("closed flags of every hypothesis follow from the published trees (bottom-up fixpoint)",
          [red for t in trees.values() for red, x in t.items() for k, h in enumerate(x["h"]) if bool(h[2]) != ("%s.H%d" % (red, k + 1) in closed)])
    check("roots.closed_by_reduction follows from the published trees", [r[0] for r in R if r[11] != (1 if (not r[9] and r[0] in closed) else 0)])
    step_no_red = [e[1] for e in E if e[17] and not any(e[1].startswith(red + ".H") for red in trees.get(R[e[11]][0], {}))]
    check("every step entry belongs to a published reduction", step_no_red)

    # ---- attestations ----
    levels = load(site, MF["files"]["levels"])
    A = load(site, MF["files"]["attestations"])
    runs = {}
    for h, rel in MF["att"].items():
        for key, lst in load(site, rel).items():
            if key[2:4] != h:
                PROBLEMS.append("att shard"); print("FAIL attestation shard key", key, h)
            runs[key] = lst
    best = {}
    for key, lst in runs.items():
        for s in lst:
            if s["result"] == "pass" and s["level"] in ("A2", "A3") and s["level"] > best.get(key, ""):
                best[key] = s["level"]
    check("levels.json == best passing level per entry of the index", {k: v for k, v in best.items() if k in by_key} != levels)
    check("attestation counts", A["counts"]["runs"] != sum(len(v) for v in runs.values()) or A["counts"]["entries_a3"] != sum(1 for v in levels.values() if v == "A3")
          or A["counts"]["entries_a2"] != sum(1 for v in levels.values() if v == "A2") or A["log"]["records"] != A["counts"]["runs"] or B["att"]["log"] != A["log"])
    if MF["files"]["log"]:
        from qedlib import attest
        ok, n, head = attest.verify_log(os.path.join(site, MF["files"]["log"]))
        check("the published log verifies and its head is the one on the page", not ok or n != A["log"]["records"] or head != A["log"]["head"])
        if a.log:
            check("the published log is the repository's log, byte for byte", read(a.log) != read(os.path.join(site, MF["files"]["log"])))
    if B["example"]:
        from qedlib import attest
        check("the example record in boot.js matches its own seal", not attest.check_seal(B["example"]))

    # ---- publish plan ----
    pp = os.path.join(site, "publish-plan.json")
    if os.path.exists(pp):
        plan = load(site, "publish-plan.json")
        ups = [u["as"] for u in plan["upload"]]
        check("publish plan: upload paths exist, boot.js and index.html are last, calls cover the list within the limits",
              any(not os.path.isfile(u["path"]) for u in plan["upload"]) or (ups[-2:] != ["js/boot.js", "index.html"] if "js/boot.js" in ups and "index.html" in ups else False)
              or [c["from"] for c in plan["calls"]] != [0] + [c["to"] for c in plan["calls"]][:-1] or (plan["calls"] and plan["calls"][-1]["to"] != len(ups))
              or any(c["to"] - c["from"] > 256 or c["bytes"] > 64 * 2 ** 20 for c in plan["calls"]) or plan["over_file_limit"])
        check("publish plan: nothing it removes is part of this build", [p for p in plan["remove"] if os.path.isfile(os.path.join(site, p)) and p in set(named)])

    # ---- against the checkout ----
    if a.repo:
        red_dir = os.path.join(a.repo, "reductions")
        mine = {}
        for fn in sorted(os.listdir(red_dir)):
            if fn.endswith(".lean") and re.match(r"^.*\.R\d+$", fn[:-5]):
                with open(os.path.join(red_dir, fn), "rb") as f:
                    mine[fn[:-5]] = hypotheses(fn[:-5], f.read().decode("utf-8", "replace"))
        check("hypothesis count of every published reduction, read independently from the checkout", [(r, n, mine.get(r)) for r, n in published_n.items() if mine.get(r) != n])
        proofs = {fn[:-5] for fn in os.listdir(os.path.join(a.repo, "proofs")) if fn.endswith(".lean")}
        check("every proof file of the checkout is an entry", sorted(proofs ^ set(by_pid))[:5])
        closed2 = fixpoint({e[1] for e in E if e[4] == 0}, mine)
        want = {r[0] for r in R if not r[9] and r[0] in closed2}
        got = {r[0] for r in R if r[11]}
        check("closed by reduction, recomputed from the checkout: %d problems" % len(want), sorted(want ^ got))
        if "mo-506803.R1" in mine:      # the problem the first importer wrongly reported as closed
            check("mo-506803 is not closed (its third hypothesis is open)", "mo-506803" in got or mine["mo-506803.R1"] != 3)
        # roots: a name is a step only when its reduction file exists
        def root_of(pid):
            while True:
                m = re.match(r"^(.*)\.R(\d+)\.H(\d+)$", pid)
                if m and "%s.R%s" % (m.group(1), m.group(2)) in mine:
                    pid = m.group(1); continue
                return pid
        check("every entry's root, recomputed from the reduction files", [e[1] for e in E if R[e[11]][0] != root_of(e[1])])
        sample = sorted(by_pid)[::97]
        wrong = []
        for pid in sample:
            with open(os.path.join(a.repo, "proofs", pid + ".lean"), "rb") as f:
                raw = f.read()
            e = by_pid[pid]
            if e[0] != "p-" + hashlib.sha256(raw).hexdigest()[:12] or e[12] != len(raw) or e[13] != raw.count(b"\n") + 1 or e[14] != len("".join(strip(raw.decode("utf-8", "replace")).split())):
                wrong.append(pid)
        check("key, bytes, lines and length of %d sampled proofs, with the independent scanner" % len(sample), wrong)

    print("\n%d problem%s" % (len(PROBLEMS), "" if len(PROBLEMS) == 1 else "s"))
    return 1 if PROBLEMS else 0


if __name__ == "__main__":
    sys.exit(main())
