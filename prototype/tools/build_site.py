#!/usr/bin/env python3
"""Assemble the static site from the importer's output, the lint policy and the attestation log.

  python3 tools/build_site.py [--log attestations/log.jsonl] [--site site] [--mark-published]

Reads   site/data/meta.json, site/data/files.json   (written by `qed ingest-l2s`)
Writes  site/data/levels.<h>.json        {entryKey: "A2" | "A3"} for entries with a passing QED run
        site/data/att/<xx>.<h>.json      {entryKey: [run summaries, newest first]}, only shards that have runs
        site/data/attestations.<h>.json  {schema, log: {head, records}, counts, runs: the latest 500}
        site/data/log.<h>.jsonl          the hash-chained log itself, byte for byte
        site/data/manifest.json          the names of every data file of this build (same object as boot.js)
        site/js/boot.js                  window.QED_BOOT = {meta, policy, manifest, att, example}
        site/publish-plan.json           what to upload and what to remove, against site/.published.json

Every data file is named by the first 8 hex digits of its SHA-256 and listed in the manifest, which
lives in boot.js. Upload the data files first and boot.js with index.html last: a visitor then gets
the old build or the new one, never a mix. boot.js does not grow with the number of runs.
"""
import argparse, collections, json, math, os, re, statistics, sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
sys.path.insert(0, ROOT)
from qedlib import attest, hashing  # noqa: E402

BOOT_LATEST = 50          # run summaries inlined in boot.js
FILE_LATEST = 500         # run summaries in attestations.<h>.json
CALL_FILES, CALL_BYTES, FILE_BYTES = 256, 64 * 2 ** 20, 32 * 2 ** 20      # limits of one publish call
LAST = ("js/boot.js", "index.html")                                        # these two go last


def _dumps(obj) -> bytes:
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def _sha(path: str) -> str:
    with open(path, "rb") as f:
        return hashing.sha256_bytes(f.read())


def _strip_about(obj):
    """The policy without its documentation fields, for the copy inlined in boot.js."""
    if isinstance(obj, dict):
        return {k: _strip_about(v) for k, v in obj.items() if not k.startswith("about")}
    return obj


def attestation_files(log_path, entry_keys):
    """(files to write {relative name format: bytes}, boot `att` object, example record, manifest att map inputs)."""
    summaries, log, example = [], {"head": "", "records": 0}, None
    raw_log = b""
    if log_path and os.path.exists(log_path):
        ok, n, head = attest.verify_log(log_path)
        if not ok:
            raise SystemExit("attestation log %s does not verify at record %d; refusing to publish it" % (log_path, n))
        log = {"head": head, "records": n}
        with open(log_path, "rb") as f:
            raw_log = f.read()
        for rec in attest.records(log_path):
            att = rec["attestation"]
            s = attest.summary(att)
            s["seq"] = rec["seq"]
            summaries.append(s)
            if att["claim"]["result"] == "pass" and att["subject"]["entry"] in entry_keys:
                example = att                   # the newest passing record, exactly as sealed
    newest = summaries[::-1]
    rank = {"A2": 2, "A3": 3}
    best, per_entry = {}, collections.defaultdict(list)
    for s in newest:
        per_entry[s["entry"]].append(s)
        if s["result"] == "pass" and rank.get(s["level"], 0) > rank.get(best.get(s["entry"]), 0):
            best[s["entry"]] = s["level"]
    known = {k: v for k, v in best.items() if k in entry_keys}
    walls = [s["wall_s"] for s in summaries if s["result"] == "pass"]
    cpus = [s["cpu_s"] for s in summaries if s["result"] == "pass"]
    counts = {"runs": len(summaries),
              "pass": sum(1 for s in summaries if s["result"] == "pass"),
              "fail": sum(1 for s in summaries if s["result"] == "fail"),
              "fault": sum(1 for s in summaries if s["result"] == "fault"),
              "entries_a2": sum(1 for v in known.values() if v == "A2"),
              "entries_a3": sum(1 for v in known.values() if v == "A3"),
              "entries_run": len({s["entry"] for s in summaries}),
              "entries_not_in_index": len({s["entry"] for s in summaries} - set(entry_keys)),
              "median_wall_s": round(statistics.median(walls), 2) if walls else 0,
              "median_cpu_s": round(statistics.median(cpus), 2) if cpus else 0,
              "cpu_s": round(sum(s["cpu_s"] for s in summaries), 1),
              "max_rss_mb": max([s["rss_mb"] for s in summaries] or [0]),
              "first_at": min([s["at"] for s in summaries if s["at"]] or [""]),
              "last_at": max([s["at"] for s in summaries if s["at"]] or [""]),
              "verifiers": dict(collections.Counter(s["verifier"] for s in summaries)),
              "sandboxes": dict(collections.Counter(s["sandbox"] for s in summaries))}
    shards = collections.defaultdict(dict)
    for key, runs in per_entry.items():
        shards[key[2:4]][key] = runs
    return {"levels": _dumps(known),
            "attestations": json.dumps({"schema": "qed.attestations/v2", "log": log, "counts": counts, "runs": newest[:FILE_LATEST]},
                                       ensure_ascii=False, indent=1).encode("utf-8"),
            "log": raw_log if log["records"] else None,
            "shards": {h: _dumps(shards[h]) for h in sorted(shards)},
            "boot": {"counts": {k: counts[k] for k in ("runs", "pass", "fail", "fault", "entries_a2", "entries_a3", "median_wall_s", "median_cpu_s",
                                                       "max_rss_mb", "first_at", "last_at")},
                     "latest": newest[:BOOT_LATEST], "log": log},
            "example": example}


def site_files(site, manifest):
    """Served path -> absolute path of every file this build serves."""
    out = {}
    for base, dirs, files in os.walk(site):
        dirs[:] = sorted(d for d in dirs if not d.startswith(".") and not (base == site and d == "data"))
        for fn in sorted(files):
            if fn.startswith(".") or (base == site and fn == "publish-plan.json") or fn.endswith((".tmp", ".pyc")):
                continue
            p = os.path.join(base, fn)
            out[os.path.relpath(p, site).replace(os.sep, "/")] = p
    listed = ["data/meta.json", "data/manifest.json"] + [v for v in manifest["files"].values() if v] + manifest["detail"]["names"] + manifest["tree"]["names"] \
        + list(manifest["tree"]["big"].values()) + list(manifest["att"].values())
    for rel in listed:
        out[rel] = os.path.join(site, rel)
    return out


def publish_plan(site, served, manifest):
    """Compare this build with what the last publish left on the host (site/.published.json)."""
    pub_path = os.path.join(site, ".published.json")
    published = {}
    if os.path.exists(pub_path):
        with open(pub_path, encoding="utf-8") as f:
            published = json.load(f).get("files", {})
    digests = {rel: _sha(p) for rel, p in served.items()}
    hashed = re.compile(r"\.[0-9a-f]{8}\.(?:json|jsonl)$")

    def order(rel):
        return (2 if rel in LAST else 1 if not hashed.search(rel) else 0, LAST.index(rel) if rel in LAST else 0, rel)

    upload = [rel for rel in sorted(served, key=order) if published.get(rel) != digests[rel]]
    remove = sorted(rel for rel in published if rel not in served)
    too_big = [rel for rel in upload if os.path.getsize(served[rel]) > FILE_BYTES]
    # calls: content-named data files first, in as few calls as the limits allow; every fixed-name file in the last call
    calls, cur = [], {"from": 0, "to": 0, "bytes": 0}
    first_fixed = next((i for i, rel in enumerate(upload) if not hashed.search(rel)), len(upload))
    for i, rel in enumerate(upload):
        size = os.path.getsize(served[rel])
        if i == first_fixed or cur["to"] - cur["from"] >= CALL_FILES or (cur["bytes"] + size > CALL_BYTES and cur["to"] > cur["from"]):
            if cur["to"] > cur["from"]:
                calls.append(cur)
            cur = {"from": i, "to": i, "bytes": 0}
        cur["to"] = i + 1; cur["bytes"] += size
    if cur["to"] > cur["from"]:
        calls.append(cur)
    return {"schema": "qed.publish-plan/v1", "build": manifest["build"], "id": manifest["id"],
            "about": "Upload `upload` in order, one publish call per entry of `calls` (indices into `upload`; each call stays under %d files and %d MiB). "
                     "Files whose names carry a content hash come first: nothing refers to them yet. The last call carries every fixed-name file, "
                     "with js/boot.js and index.html at its end, and the `remove` list. After it succeeds run tools/build_site.py --mark-published. "
                     "Removing the old files ends open sessions of the previous build at their next data request; a reload fixes them."
                     % (CALL_FILES, CALL_BYTES // 2 ** 20),
            "upload": [{"as": rel, "path": served[rel]} for rel in upload],
            "remove": remove,
            "calls": calls,
            "unchanged": len(served) - len(upload),
            "bytes": sum(os.path.getsize(served[rel]) for rel in upload),
            "over_file_limit": too_big}, digests


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--log", default=None, help="hash-chained attestation log to publish (default: none)")
    ap.add_argument("--site", default=os.path.join(ROOT, "site"))
    ap.add_argument("--mark-published", action="store_true", help="record this build as what the host now serves (run after a successful publish)")
    a = ap.parse_args(argv)
    site = os.path.abspath(a.site)
    data = os.path.join(site, "data")
    for need in ("meta.json", "files.json"):
        if not os.path.exists(os.path.join(data, need)):
            raise SystemExit("site/data/%s is missing: run `python3 -I tools/qed.py ingest-l2s ... --out %s` first" % (need, data))
    with open(os.path.join(data, "meta.json"), encoding="utf-8") as f:
        meta = json.load(f)
    with open(os.path.join(data, "files.json"), encoding="utf-8") as f:
        files = json.load(f)
    with open(os.path.join(ROOT, "policy", "qed-strict-1.json"), encoding="utf-8") as f:
        policy = json.load(f)
    with open(os.path.join(data, files["entries"]), encoding="utf-8") as f:
        entry_keys = {row[0] for row in json.load(f)}

    A = attestation_files(a.log, entry_keys)
    os.makedirs(os.path.join(data, "att"), exist_ok=True)
    written = set()

    def put(fmt, payload):
        rel = fmt % hashing.sha256_bytes(payload)[:8]
        path = os.path.join(data, rel)
        if not (os.path.exists(path) and os.path.getsize(path) == len(payload)):
            with open(path + ".tmp", "wb") as fh:
                fh.write(payload)
            os.replace(path + ".tmp", path)
        written.add(rel)
        return "data/" + rel

    manifest = {"schema": "qed.manifest/v1", "build": meta["generated_at"], "id": "",
                "files": {"entries": "data/" + files["entries"], "roots": "data/" + files["roots"],
                          "levels": put("levels.%s.json", A["levels"]), "attestations": put("attestations.%s.json", A["attestations"]),
                          "log": put("log.%s.jsonl", A["log"]) if A["log"] is not None else None},
                "detail": {"bits": int(math.log2(len(files["detail"]))), "names": ["data/" + n for n in files["detail"]]},
                "tree": {"shards": len(files["tree"]), "names": ["data/" + n for n in files["tree"]],
                         "big": {k: "data/" + v for k, v in sorted(files["tree_big"].items())}},
                "att": {h: put("att/" + h + ".%s.json", payload) for h, payload in A["shards"].items()}}
    manifest["id"] = hashing.digest_of({k: manifest[k] for k in ("files", "detail", "tree", "att")})[:12]
    missing = [p for p in [v for v in manifest["files"].values() if v] + manifest["detail"]["names"] + manifest["tree"]["names"]
               + list(manifest["tree"]["big"].values()) + list(manifest["att"].values()) if not os.path.exists(os.path.join(site, p))]
    if missing:
        raise SystemExit("files named by the manifest are missing (run the importer again): %s" % ", ".join(missing[:5]))
    # drop other generations of the files this script owns, and the first layout's fixed name
    pat = re.compile(r"^(?:levels|attestations|log)(?:\.[0-9a-f]{8})?\.(?:json|jsonl)$")
    for fn in os.listdir(data):
        if pat.match(fn) and fn not in written:
            os.remove(os.path.join(data, fn))
    for fn in os.listdir(os.path.join(data, "att")):
        if "att/" + fn not in written:
            os.remove(os.path.join(data, "att", fn))

    with open(os.path.join(data, "manifest.json"), "w", encoding="utf-8") as f:
        json.dump(manifest, f, ensure_ascii=False, indent=1)
    boot = {"meta": meta, "policy": _strip_about(policy), "manifest": manifest, "att": A["boot"], "example": A["example"]}
    js = "window.QED_BOOT = " + json.dumps(boot, ensure_ascii=False, separators=(",", ":")).replace("<", "\\u003c").replace("\u2028", "\\u2028").replace("\u2029", "\\u2029") + ";\n"
    os.makedirs(os.path.join(site, "js"), exist_ok=True)
    with open(os.path.join(site, "js", "boot.js"), "w", encoding="utf-8") as f:
        f.write(js)

    served = site_files(site, manifest)
    plan, digests = publish_plan(site, served, manifest)
    with open(os.path.join(site, "publish-plan.json"), "w", encoding="utf-8") as f:
        json.dump(plan, f, ensure_ascii=False, indent=1)
    if a.mark_published:
        with open(os.path.join(site, ".published.json"), "w", encoding="utf-8") as f:
            json.dump({"schema": "qed.published/v1", "build": manifest["build"], "id": manifest["id"], "files": dict(sorted(digests.items()))}, f, indent=1)
    unreferenced = sorted(os.path.relpath(os.path.join(b, fn), site).replace(os.sep, "/") for b, _, fs in os.walk(data) for fn in fs
                          if os.path.relpath(os.path.join(b, fn), site).replace(os.sep, "/") not in served)
    print(json.dumps({"build": manifest["build"], "id": manifest["id"], "runs": A["boot"]["counts"]["runs"], "log": A["boot"]["log"],
                      "boot_bytes": len(js.encode("utf-8")), "site_files": len(served), "site_bytes": sum(os.path.getsize(p) for p in served.values()),
                      "upload": len(plan["upload"]), "upload_bytes": plan["bytes"], "calls": len(plan["calls"]), "remove": len(plan["remove"]),
                      "not_served": unreferenced, "marked_published": bool(a.mark_published)}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
