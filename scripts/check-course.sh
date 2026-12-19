#!/usr/bin/env bash
# Check every Lean task of the course through a running QED site and its worker (docs/learn.md,
# "Checking the course"). For each task without `needs`:
#   reference  the task's reference file passes: with `sorry` as the proof the outcome is `sorry`
#              (`warnings` when the task wants none); a region that is not a proof is the
#              solution, which must be solved
#   solution   the video's solution comes out `solved`
#   starter    the starter ends with an outcome of the site other than solved or fault (a prompt
#              task whose starter is its answer is exempt)
# One line per task and variant: `ok|FAIL|skip <task> <variant> <outcome> <detail>`; exit 1 on
# any FAIL.
#
# usage: scripts/check-course.sh <base-url> [task …]
#   QED_COURSE_FILE   the course file (default web/courses/lean-4-from-scratch.json)
#   QED_CHECK_TIMEOUT seconds to wait for each check (default 1800)
# The site must run with QED_TRUST_PROXY=1, as scripts/course-stack.sh starts it locally: each
# check names an address of its own in X-Forwarded-For, since a site takes 60 checks an hour
# from one address. Never point it at a site that trusts the header without a proxy.
set -euo pipefail
[ $# -ge 1 ] || { echo "usage: scripts/check-course.sh <base-url> [task …]" >&2; exit 2; }
# A course file named relative to the caller's directory stays that file after the cd.
course_file=${QED_COURSE_FILE:-web/courses/lean-4-from-scratch.json}
case $course_file in /*) ;; *) [ -n "${QED_COURSE_FILE:-}" ] && course_file=$PWD/$course_file ;; esac
cd "$(dirname "$0")/.."
export QED_COURSE_FILE=$course_file
exec python3 -I - "$@" <<'PY'
import http.cookiejar
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

base = sys.argv[1].rstrip("/")
only = set(sys.argv[2:])
course = json.load(open(os.environ["QED_COURSE_FILE"]))
timeout = float(os.environ.get("QED_CHECK_TIMEOUT", "1800"))
slug = course["slug"]
jar = http.cookiejar.CookieJar()
opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
sent = 0


def request(path, data=None):
    """JSON from the site, or the site's error as (status, body)."""
    global sent
    headers = {"Accept": "application/json", "Origin": base}
    if data is not None:
        sent += 1
        headers["X-Forwarded-For"] = f"198.18.{sent // 250}.{sent % 250 + 1}"
        data = urllib.parse.urlencode(data).encode()
    req = urllib.request.Request(base + path, data=data, headers=headers)
    try:
        with opener.open(req, timeout=60) as r:
            return r.status, json.load(r)
    except urllib.error.HTTPError as e:
        body = e.read().decode(errors="replace")
        try:
            return e.code, json.loads(body)
        except ValueError:
            return e.code, {"message": body[:200]}


def one_line(s):
    return " ".join((s or "").split())[:240]


def variants(t):
    proof = t.get("given", "").rstrip().endswith(":= by")
    starter, solution = t.get("starter", ""), t.get("solution", "")
    out = []
    if t.get("expect"):
        region = "  sorry" if proof else (solution if solution.strip() else starter)
        # A proof's reference leaves it as sorry, which a task that wants no warnings reports
        # first. Either outcome needs the reference to have verified; a broken one is a fault.
        outcome = ("warnings" if t.get("require", {}).get("clean") else "sorry") if proof else "solved"
        out.append(("reference", region, outcome))
    else:
        out.append(("reference", None, "none: the task has no expected names"))
    out.append(("solution", solution, "solved"))
    if t.get("prompt") and starter.strip() == solution.strip():
        out.append(("starter", None, "exempt: a prompt whose starter is its answer"))
    else:
        out.append(("starter", starter, "unsolved"))
    return out


# The outcomes a check of the site can end with (`qed_core::learn_rules::CODES`). A starter
# must end with one of them that is not `solved` or `fault`: a timeout, an HTTP error or a check
# without an outcome says nothing about the starter.
CODES = {
    "solved", "failed", "changed", "missing", "sorry", "axioms", "warnings", "forbidden",
    "other_error", "not_minimal", "not_equivalent", "plan_changed", "same_project", "fault",
}


def judge(expect, outcome):
    if expect == "unsolved":
        return outcome in CODES - {"solved", "fault"}
    return outcome == expect


# Send every check first, in course order, then read them in the same order: a plan's check
# (`plan_of`) is judged when it is read, after the plan it names was solved.
pending, failed = [], 0
for e in course["episodes"]:
    for n, t in enumerate(e["tasks"], 1):
        task = f"{e['code']}.{n}"
        if t.get("kind", "lean") != "lean" or (only and task not in only):
            continue
        if t.get("needs"):
            print(f"skip {task} - needs {t['needs']}", flush=True)
            continue
        for variant, region, expect in variants(t):
            if region is None:
                print(f"skip {task} {variant} - {expect}", flush=True)
                continue
            status, body = request(f"/learn/{slug}/checks", {"task": task, "proof": region})
            if status != 202:
                print(f"FAIL {task} {variant} http-{status} {one_line(body.get('message'))}", flush=True)
                failed += 1
                continue
            pending.append((task, variant, expect, body["url"]))

for task, variant, expect, url in pending:
    deadline = time.monotonic() + timeout
    while True:
        status, c = request(url)
        if status == 200 and c.get("state") == "done":
            outcome = c.get("outcome") or ""
            detail = c.get("detail") or ""
            break
        if status != 200 or time.monotonic() > deadline:
            outcome, detail = (f"http-{status}", c.get("message")) if status != 200 else ("timeout", c.get("step"))
            break
        time.sleep(3)
    ok = judge(expect, outcome)
    failed += not ok
    print(f"{'ok' if ok else 'FAIL'} {task} {variant} {outcome} {one_line(detail)}", flush=True)

sys.exit(1 if failed else 0)
PY
