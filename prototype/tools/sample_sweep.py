#!/usr/bin/env python3
"""Write a stratified list of problem ids for a re-verification sweep.

  python3 -I tools/sample_sweep.py [--log attestations/superseded/log-0.1.0.jsonl ...] [--n 40] [--seed 1] [--out queue/sweep.txt]

The list starts with every id that an earlier log already holds a run for (so the records of a superseded
verifier are replaced first), in log order. Then N more ids follow, spread evenly over the ten deciles of
proof size, taken only from entries the verifier can plan in the Mathlib-only environment (index flag 128
not set), with at most two per solver. The same seed gives the same list for the same index.

The earlier runs were the smallest proofs in the registry; this sample is what makes timing figures say
something about ordinary ones. Prints the list size and the size distribution.
"""
import argparse, json, os, random, sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
PER_SOLVER = 2
NEEDS_MORE = 128          # index flag: the entry needs more than the Mathlib-only environment


def _load(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def old_ids(log_paths):
    """Problem ids (subject.source_id) and entry keys of the runs in earlier logs, in order, each once."""
    out, seen = [], set()
    for p in log_paths:
        with open(p, encoding="utf-8") as f:
            for line in f:
                if line.strip():
                    s = json.loads(line)["attestation"]["subject"]
                    key = (s.get("source_id") or "", s.get("entry") or "")
                    if key not in seen:
                        seen.add(key); out.append(key)
    return out


def sample(site, first, n=40, seed=1):
    """`first`: ids (or (id, entry key) pairs) that open the list. Returns {"ids", "deciles", "first", "dropped"}."""
    mf = _load(os.path.join(site, "data", "manifest.json"))
    entries = _load(os.path.join(site, mf["files"]["entries"]))
    by_pid = {e[1]: e for e in entries}
    by_key = {e[0]: e for e in entries}
    ids, dropped = [], []
    for item in first:
        pid, key = (item, "") if isinstance(item, str) else item
        e = by_pid.get(pid) or by_key.get(key)
        if e is None:
            dropped.append(pid or key)
        elif e[1] not in ids:
            ids.append(e[1])
    n_first = len(ids)
    pool = sorted((e for e in entries if not e[16] & NEEDS_MORE), key=lambda e: (e[12], e[1]))        # by size in bytes
    taken = set(ids)
    per_solver, parts, picked = {}, [], []
    for d in range(10):
        part = pool[len(pool) * d // 10:len(pool) * (d + 1) // 10]
        order = sorted(part, key=lambda e: e[1])
        random.Random("%s:%d" % (seed, d)).shuffle(order)
        parts.append((part, order)); picked.append([])

    def take(d, want):
        for e in parts[d][1]:
            if len(picked[d]) >= want:
                break
            if e[1] in taken or per_solver.get(e[5], 0) >= PER_SOLVER:
                continue
            picked[d].append(e); taken.add(e[1]); per_solver[e[5]] = per_solver.get(e[5], 0) + 1

    for d in range(10):                                   # an even share per decile ...
        take(d, n * (d + 1) // 10 - n * d // 10)
    progress = True
    while sum(map(len, picked)) < n and progress:         # ... and what a decile could not give comes from the others, one at a time
        progress = False
        for d in range(10):
            if sum(map(len, picked)) < n:
                before = len(picked[d]); take(d, before + 1); progress = progress or len(picked[d]) > before
    deciles = []
    for d in range(10):
        part = parts[d][0]
        ids += [e[1] for e in picked[d]]
        deciles.append({"decile": d + 1, "entries": len(part), "bytes_min": part[0][12] if part else 0, "bytes_max": part[-1][12] if part else 0,
                        "picked": len(picked[d]), "picked_bytes": sorted(e[12] for e in picked[d])})
    sizes = sorted(by_pid[i][12] for i in ids[:n_first])
    return {"ids": ids, "deciles": deciles, "pool": len(pool), "dropped": dropped,
            "first": {"n": n_first, "bytes_min": sizes[0] if sizes else 0, "bytes_median": sizes[len(sizes) // 2] if sizes else 0, "bytes_max": sizes[-1] if sizes else 0}}


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--site", default=os.path.join(ROOT, "site"))
    ap.add_argument("--log", action="append", default=None, help="earlier log whose ids go first (repeatable; default: attestations/superseded/*.jsonl, else attestations/log.jsonl)")
    ap.add_argument("--n", type=int, default=40, help="how many more ids to add (default 40)")
    ap.add_argument("--seed", default="1")
    ap.add_argument("--out", default=os.path.join(ROOT, "queue", "sweep.txt"))
    a = ap.parse_args(argv)
    logs = a.log
    if logs is None:
        sup = os.path.join(ROOT, "attestations", "superseded")
        logs = sorted(os.path.join(sup, f) for f in os.listdir(sup) if f.endswith(".jsonl")) if os.path.isdir(sup) else []
        if not logs and os.path.exists(os.path.join(ROOT, "attestations", "log.jsonl")):
            logs = [os.path.join(ROOT, "attestations", "log.jsonl")]
    r = sample(a.site, old_ids(logs), a.n, a.seed)
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    with open(a.out, "w", encoding="utf-8") as f:
        f.write("\n".join(r["ids"]) + "\n")
    f1 = r["first"]
    print("%d ids written to %s" % (len(r["ids"]), a.out))
    print("  %d from earlier logs (%s): %d to %d bytes, median %d" % (f1["n"], ", ".join(os.path.relpath(p, ROOT) for p in logs) or "none", f1["bytes_min"], f1["bytes_max"], f1["bytes_median"]))
    if r["dropped"]:
        print("  %d ids of earlier logs are no longer in the index: %s" % (len(r["dropped"]), ", ".join(r["dropped"][:5])))
    print("  %d more, seed %s, from %d entries the Mathlib-only environment can check, at most %d per solver:" % (len(r["ids"]) - f1["n"], a.seed, r["pool"], PER_SOLVER))
    print("  decile   entries   size range (bytes)        picked   sizes picked")
    for d in r["deciles"]:
        print("  %6d   %7d   %9d .. %-9d   %6d   %s" % (d["decile"], d["entries"], d["bytes_min"], d["bytes_max"], d["picked"], " ".join(map(str, d["picked_bytes"]))))
    return 0


if __name__ == "__main__":
    sys.exit(main())
