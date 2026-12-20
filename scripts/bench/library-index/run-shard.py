"""Index one shard of the parts of a library image, measure each step and load its rows into Postgres.

A bench helper for .github/workflows/bench-library-index.yaml (branch bench/library-index only).
For each part whose number modulo SHARDS is SHARD, it runs qed-index as a production step would
(the 1,800 s limit), reads the output with QED's bounded reader, loads the rows into the tables of
migrations 0470 to 0474, and writes one JSON line of measurements. At the end it writes the size of
each table.

    python3 run-shard.py PLAN SHARD SHARDS OUT
    (PGURL, IMAGE_SHA256, ENVID, GITHASH in the environment; qed-index and qed-verify on PATH)
"""

import glob
import json
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import load  # noqa: E402

LIMIT = 1800


def psql(*args, stdin=None):
    return subprocess.run(["psql", os.environ["PGURL"], "-v", "ON_ERROR_STOP=1", "-qAt", *args],
                          check=True, capture_output=True, text=True, input=stdin).stdout


def main():
    plan, shard, shards, out = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
    image, env, githash = os.environ["IMAGE_SHA256"], os.environ["ENVID"], os.environ["GITHASH"]
    basis = "given"
    os.makedirs(out, exist_ok=True)
    parts = [json.loads(l) for l in open(plan, encoding="utf-8")]
    mine = [p for p in parts if p["index"] % shards == shard]
    for f in sorted(glob.glob("migrations/047*.sql")):
        psql("-f", f)
    psql("-c", f"""insert into library_indexes
        (image_sha256, environment_id, image, basis, format, lean_githash, parts, modules)
        values ('{image}', '{env}', 'ghcr.io/stubbi/qed-env@sha256:{image}', '{basis}',
                'qed.library-index/v1', '{githash}', {len(parts)},
                {sum(len(p['modules']) for p in parts)})""")
    psql("-c", "create unlogged table uses_stage (image_sha256 text, name text, uses integer)")
    results = open(os.path.join(out, "parts.jsonl"), "a", encoding="utf-8")
    work = os.path.join(out, "work")
    os.makedirs(work, exist_ok=True)
    for p in mine:
        idx = p["index"]
        ndjson = os.path.join(work, "part.ndjson")
        timing = os.path.join(work, "time.txt")
        log = os.path.join(out, f"part-{idx}.log")
        t0 = time.time()
        with open(log, "w", encoding="utf-8") as lf:
            code = subprocess.run(
                ["/usr/bin/time", "-f", "%e %M %U %S", "-o", timing, "timeout", str(LIMIT),
                 "qed-index", ndjson, *p["modules"]],
                stdout=lf, stderr=subprocess.STDOUT).returncode
        wall = time.time() - t0
        try:
            secs, rss, user, system = open(timing).read().split()[-4:]
        except ValueError:
            secs, rss, user, system = wall, 0, 0, 0
        rec = {"part": idx, "modules": len(p["modules"]), "olean_bytes": p["olean_bytes"],
               "exit": code, "seconds": float(secs), "max_rss_kib": int(rss),
               "user": float(user), "system": float(system)}
        if code == 0 and os.path.exists(ndjson):
            rec["output_bytes"] = os.path.getsize(ndjson)
            t1 = time.time()
            r = subprocess.run(["qed-verify", "library-index", "read", "--index", ndjson,
                                "--githash", githash, *p["modules"]],
                               capture_output=True, text=True)
            rec["read_seconds"] = round(time.time() - t1, 2)
            rec["read_ok"] = r.returncode == 0
            if r.returncode != 0:
                rec["read_error"] = r.stderr[-2000:]
            else:
                mods = [json.loads(l) for l in r.stdout.splitlines() if l.strip()]
                rec["constants"] = sum(m["constants"] for m in mods)
                rec["declarations"] = sum(m["declarations"] for m in mods)
                rec["syntax"] = sum(m["syntax"] for m in mods)
                rec["truncated"] = sum(m["truncated"] for m in mods)
                rec["errors"] = sum(m["errors"] for m in mods)
                rec["dropped"] = sum(m["dropped"]["auxiliary"] + m["dropped"]["sorry"] for m in mods)
                for k in ["internal", "auxiliary", "sorry"]:
                    rec["left_" + k] = sum(m["left_out"][k] for m in mods)
                rec["max_module_bytes"] = max(m["bytes"] for m in mods)
                rec["longest_line"] = max(m["longest_line"] for m in mods)
                csvdir = os.path.join(work, "csv")
                subprocess.run(["rm", "-rf", csvdir], check=True)
                sys.argv = ["load.py", ndjson, image, basis, str(idx), csvdir]
                t2 = time.time()
                load.main()
                for table, target in [("modules", "library_index_modules"),
                                      ("decls", "library_index_decls"),
                                      ("syntax", "library_index_syntax"),
                                      ("uses", "uses_stage")]:
                    psql("-c", f"\\copy {target} from '{os.path.join(csvdir, table + '.csv')}' with (format csv)")
                rec["load_seconds"] = round(time.time() - t2, 2)
            if idx == mine[0]["index"]:
                subprocess.run(f"head -c 3000000 {ndjson} > {out}/sample-part-{idx}.ndjson",
                               shell=True, check=True)
        else:
            rec["log_tail"] = open(log, encoding="utf-8", errors="replace").read()[-3000:]
        if os.path.exists(ndjson):
            os.remove(ndjson)
        print(json.dumps(rec), flush=True)
        results.write(json.dumps(rec) + "\n")
        results.flush()
    psql("-c", "insert into library_index_uses select image_sha256, name, sum(uses) "
               "from uses_stage group by 1, 2")
    psql("-c", "vacuum analyze")
    sizes = {}
    for t in ["library_index_modules", "library_index_decls", "library_index_syntax",
              "library_index_uses"]:
        total, table, rows = psql("-c", f"select pg_total_relation_size('{t}'), "
                                        f"pg_table_size('{t}'), (select count(*) from {t})").strip().split("|")
        sizes[t] = {"total_bytes": int(total), "table_bytes": int(table), "rows": int(rows)}
    json.dump(sizes, open(os.path.join(out, "sizes.json"), "w"))
    print(json.dumps(sizes))


if __name__ == "__main__":
    main()
