"""Sum the shards of the library index bench into one report (branch bench/library-index only).

    python3 summary.py RESULTS_DIR PLAN
"""

import glob
import json
import sys

root, plan = sys.argv[1], sys.argv[2]
parts = [json.loads(l) for f in sorted(glob.glob(f"{root}/**/parts.jsonl", recursive=True))
         for l in open(f, encoding="utf-8")]
planned = [json.loads(l) for l in open(plan, encoding="utf-8")]
sizes = [json.load(open(f)) for f in glob.glob(f"{root}/**/sizes.json", recursive=True)]
ok = [p for p in parts if p["exit"] == 0 and p.get("read_ok")]
bad = [p for p in parts if not (p["exit"] == 0 and p.get("read_ok"))]


def total(k, xs=ok):
    return sum(p.get(k, 0) for p in xs)


def gib(b):
    return f"{b / 2**30:.2f} GiB"


secs = sorted(p["seconds"] for p in parts)
report = {
    "parts_planned": len(planned),
    "parts_run": len(parts),
    "parts_ok": len(ok),
    "parts_failed": [{k: p.get(k) for k in ["part", "exit", "seconds", "max_rss_kib",
                                            "read_error", "log_tail"]} for p in bad],
    "modules": total("modules", parts),
    "constants": total("constants"),
    "declarations": total("declarations"),
    "syntax": total("syntax"),
    "left_internal": total("left_internal"),
    "left_auxiliary": total("left_auxiliary"),
    "left_sorry": total("left_sorry"),
    "dropped_by_reader": total("dropped"),
    "truncated": total("truncated"),
    "errors": total("errors"),
    "output_bytes": total("output_bytes"),
    "step_seconds_total": round(sum(secs), 1),
    "step_seconds_max": max(secs) if secs else None,
    "step_seconds_median": secs[len(secs) // 2] if secs else None,
    "max_rss_kib_max": max((p["max_rss_kib"] for p in parts), default=None),
    "max_module_bytes": max((p.get("max_module_bytes", 0) for p in ok), default=None),
    "longest_line": max((p.get("longest_line", 0) for p in ok), default=None),
    "read_seconds_total": round(total("read_seconds"), 1),
    "load_seconds_total": round(total("load_seconds"), 1),
    "postgres": {t: {k: sum(s[t][k] for s in sizes) for k in ["total_bytes", "table_bytes", "rows"]}
                 for t in (sizes[0] if sizes else {})},
}
report["postgres_total_bytes"] = sum(v["total_bytes"] for v in report["postgres"].values())
print(json.dumps(report, indent=1))
lines = ["## Library index of v4.33.1-fc-9097e2f9", "",
         f"- parts: {len(ok)} of {len(planned)} ok, {len(bad)} failed",
         f"- modules {report['modules']}, constants {report['constants']}, "
         f"rows {report['declarations']}, syntax {report['syntax']}",
         f"- left out: internal {report['left_internal']}, auxiliary {report['left_auxiliary']}, "
         f"sorry {report['left_sorry']}; dropped by the reader {report['dropped_by_reader']}",
         f"- output {gib(report['output_bytes'])}; largest module {report['max_module_bytes']} B; "
         f"longest line {report['longest_line']} B",
         f"- step time: total {report['step_seconds_total']} s, median "
         f"{report['step_seconds_median']} s, max {report['step_seconds_max']} s; "
         f"peak RSS {report['max_rss_kib_max']} KiB",
         f"- Postgres: {gib(report['postgres_total_bytes'])} with indexes"]
for t, v in report["postgres"].items():
    lines.append(f"  - {t}: {v['rows']} rows, {gib(v['total_bytes'])} "
                 f"({gib(v['table_bytes'])} without indexes)")
print("\n".join(lines))
with open(f"{root}/summary.md", "w") as f:
    f.write("\n".join(lines) + "\n")
json.dump(report, open(f"{root}/summary.json", "w"), indent=1)
