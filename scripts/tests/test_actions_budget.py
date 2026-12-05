"""The Actions minutes that the schedules of every workflow cost in 30 days.

stubbi/qed, stubbi/cloud and the rest of the account share one pool of included Actions minutes
on GitHub-hosted runners, and stubbi/sciencehub stopped deploying when it ran out on 4 Oct 2026.
GitHub bills every job at least one minute. This test counts every scheduled job run in 30 days,
at one minute per job, or at the job's timeout when the job is known to take longer, and fails
above BUDGET. Event-driven runs (pull requests, pushes, CI finishing) are not counted: they
follow the work. docs/deployment.md, "Actions minutes", has the numbers.
"""

import unittest

import yaml

from support import ROOT

WORKFLOW_DIR = ROOT / ".github" / "workflows"
BUDGET = 500
DAYS = 30
# Scheduled jobs that take longer than a minute, billed at their timeout: (workflow, job).
SLOW = set()


def on(workflow):
    # PyYAML reads the key `on` as the boolean true.
    return workflow.get("on", workflow.get(True)) or {}


def expand(field, low, high):
    """The values a cron field matches: `*`, `n`, `a-b`, `*/s`, `a-b/s`, `a/s`, joined by commas."""
    values = set()
    for part in field.split(","):
        step = 1
        if "/" in part:
            part, s = part.split("/")
            step = int(s)
        if part == "*":
            first, last = low, high
        elif "-" in part:
            first, last = (int(x) for x in part.split("-"))
        else:
            first = int(part)
            last = high if step > 1 else first
        values.update(v for v in range(first, last + 1, step) if low <= v <= high)
    return values


def runs_in_30_days(cron):
    """How often `cron` fires in 30 days. Restricted days of the month or week count as the
    share of a 30-day month they cover; both restricted count as their union, an upper bound."""
    minute, hour, dom, month, dow = cron.split()
    per_day = len(expand(minute, 0, 59)) * len(expand(hour, 0, 23))
    days_of_month = len(expand(dom, 1, 31) & set(range(1, DAYS + 1)))
    days_of_week = len(expand(dow, 0, 7) - {7} | ({0} if "7" in dow.split(",") else set()))
    if dom == "*" and dow == "*":
        days = DAYS
    elif dom == "*":
        days = DAYS * days_of_week / 7
    elif dow == "*":
        days = days_of_month
    else:
        days = min(DAYS, days_of_month + DAYS * days_of_week / 7)
    months = 1 if month == "*" else len(expand(month, 1, 12)) / 12
    return per_day * days * months


def matrix_size(job):
    matrix = (job.get("strategy") or {}).get("matrix") or {}
    size = 1
    for key, values in matrix.items():
        if key not in ("include", "exclude") and isinstance(values, list):
            size *= len(values)
    return size


def scheduled_minutes():
    """(workflow, runs in 30 days, minutes per run, minutes in 30 days) for each scheduled workflow."""
    rows = []
    for path in sorted(WORKFLOW_DIR.glob("*.y*ml")):
        workflow = yaml.safe_load(path.read_text())
        crons = [entry["cron"] for entry in on(workflow).get("schedule") or []]
        if not crons:
            continue
        runs = sum(runs_in_30_days(c) for c in crons)
        per_run = sum(
            matrix_size(job) * (job.get("timeout-minutes", 360) if (path.name, name) in SLOW else 1)
            for name, job in workflow["jobs"].items()
        )
        rows.append((path.name, runs, per_run, runs * per_run))
    return rows


class Cron(unittest.TestCase):
    def test_counts_runs_in_30_days(self):
        for cron, runs in (
            ("*/10 * * * *", 4320),
            ("7,37 * * * *", 1440),
            ("41 */6 * * *", 120),
            ("7 */2 * * *", 360),
            ("0 3 * * *", 30),
            ("0 3 1 * *", 1),
            ("0 3 * * 1-5", 30 * 5 / 7),
        ):
            self.assertAlmostEqual(runs_in_30_days(cron), runs, places=6, msg=cron)


class Budget(unittest.TestCase):
    def test_new_main_ci_cancels_disposable_superseded_validation(self):
        ci = yaml.safe_load((WORKFLOW_DIR / "ci.yaml").read_text())
        self.assertEqual(ci["concurrency"], {
            "group": "${{ github.workflow }}-${{ github.ref }}", "cancel-in-progress": True,
        })
        for job in ci["jobs"].values():
            self.assertNotIn("environment", job, "cancellable CI must not reach production credentials")
            self.assertNotEqual(job.get("permissions", {}).get("packages"), "write")

    def test_the_schedules_stay_within_the_budget(self):
        rows = scheduled_minutes()
        total = sum(r[3] for r in rows)
        table = "\n".join(f"  {w}: {runs:.0f} runs x {per} min = {mins:.0f} min" for w, runs, per, mins in rows)
        self.assertLessEqual(total, BUDGET, f"scheduled jobs cost {total:.0f} minutes in 30 days:\n{table}")

    def test_every_scheduled_job_has_a_timeout(self):
        for path in sorted(WORKFLOW_DIR.glob("*.y*ml")):
            workflow = yaml.safe_load(path.read_text())
            if on(workflow).get("schedule"):
                for name, job in workflow["jobs"].items():
                    self.assertIn("timeout-minutes", job, f"{path.name}: {name}")


if __name__ == "__main__":
    for workflow, runs, per_run, minutes in scheduled_minutes():
        print(f"{workflow}: {runs:.0f} runs x {per_run} min = {minutes:.0f} min in {DAYS} days")
