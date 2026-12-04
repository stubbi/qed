"""Turn the open-math-agents pairs, as the prototype's importer wrote them, into the JSON the seed
tool reads. Run with python3 -I. Reads only; writes one file.

  python3 -I pairs_extract.py <prototype site/data dir> <attestations dir> <out.json> [--sample N]
"""
import glob, json, os, random, sys

data, attdir, out = sys.argv[1:4]
sample = int(sys.argv[sys.argv.index("--sample") + 1]) if "--sample" in sys.argv else 0
files = json.load(open(os.path.join(data, "files.json")))
meta = json.load(open(os.path.join(data, "meta.json")))
entries = json.load(open(os.path.join(data, files["entries"])))
roots = json.load(open(os.path.join(data, files["roots"])))
cols = meta["columns"]
rcols = meta["root_columns"]
C = {c: i for i, c in enumerate(cols)}
R = {c: i for i, c in enumerate(rcols)}
outcomes = meta["outcomes"]
people, agents, models = meta["people"], meta["agents"], meta["models"]
sources, fields = meta["sources"], meta["fields"]
root_by_id = {r[R["id"]]: r for r in roots}

atts = {}
for p in glob.glob(os.path.join(attdir, "*.json")):
    a = json.load(open(p))
    a["subject"]["source"] = "open-math-agents"
    atts[a["subject"]["entry"]] = a

keys = [e[C["key"]] for e in entries]
chosen = set(atts)
if sample:
    rnd = random.Random(7)
    rest = [k for k in keys if k not in chosen]
    chosen |= set(rnd.sample(rest, max(0, sample - len(chosen))))
else:
    chosen = set(keys)

shard_count = meta["shards"]["detail"]
details = {}
for path in files["detail"]:
    d = json.load(open(os.path.join(data, path)))
    for k, v in d.items():
        if k in chosen:
            details[k] = v

def at(lst, i):
    return lst[i] if isinstance(i, int) and 0 <= i < len(lst) else None

rows = []
for e in entries:
    k = e[C["key"]]
    if k not in chosen:
        continue
    d = details.get(k, {})
    root = root_by_id.get(e[C["root"]]) if isinstance(e[C["root"]], str) else at(roots, e[C["root"]])
    rows.append({
        "key": k,
        "problem": e[C["pid"]],
        "title": e[C["title"]],
        "outcome": at(outcomes, e[C["outcome"]]),
        "polarity": "disproof" if e[C["polarity"]] else "proof",
        "solver": at(people, e[C["person"]]),
        "agent": at(agents, e[C["agent"]]),
        "model": at(models, e[C["model"]]),
        "pr": e[C["pr"]] or None,
        "merged_at": e[C["ts"]] or None,
        "bytes": e[C["bytes"]],
        "statement": d.get("stmt"),
        "statement_sha256": d.get("ssha"),
        "proof_sha256": d.get("sha"),
        "imports": d.get("imports", []),
        "source": root and at(sources, root[R["source"]]),
        "fields": [at(fields, f) for f in (root[R["fields"]] if root else [])],
        "url": root and root[R["url"]],
        "attestation": atts.get(k),
    })
json.dump({"commit": meta["source"]["commit"], "rows": rows}, open(out, "w"), ensure_ascii=False, separators=(",", ":"))
print(len(rows), "rows,", sum(1 for r in rows if r["attestation"]), "with attestations")
