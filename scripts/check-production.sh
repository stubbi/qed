#!/usr/bin/env bash
#
# Checks the public version and database health even before the first image hand-off, then
# whether production works through its queue, then whether it keeps up with main's latest release.
#
# From $SITE/api/v1/status it finds verify jobs that are ready while no run of any visibility
# ended with a result in two hours; a library replay that has a failed root, a root that faulted on
# each of its attempts, or a root that has not passed in the 24 hours since its last run started
# (the status gives no start of the replay itself, and no root starts before it); and more than 4
# worker processes started within an hour of the last two. The status counts a worker from its
# first claim that still names it, a lower bound. It judges only replays of images the worker
# still uses (`in_use`): replay rows stay after the worker pins another image. Jobs of the cost
# classes in PARKED_CLASSES (comma-separated; XL when unset, the class QED_CLASSES parks in
# stubbi/cloud) never run, so they do not count as ready. A release whose status lacks these
# fields is reported and not judged.
#
# Then it compares production with main's latest release when a hand-off exists. It reads the
# newest release the Images workflow handed to stubbi/cloud (scripts/last-deploy.sh, environment
# image-handoff) and the commit that $SITE/api/v1/version reports. It passes when production runs
# that commit or a later one, and while the release is younger than LAG_MINUTES. It finds a problem
# when production still runs an older commit LAG_MINUTES after the hand-off.
#
# It fails at once when $SITE/api/v1/version does not answer with a commit. Otherwise it runs every
# check and then fails once, naming each problem it found, so a stall never hides a release that
# did not arrive. GitHub then notifies the repository's watchers of the failed run.
#
#   GH_TOKEN=<token> QED_PRODUCTION=held|live scripts/check-production.sh
#
# While QED_PRODUCTION is `held` (stubbi/cloud has not activated QED) it reports what it finds and
# exits 0. Needs a checkout with main's history, curl, gh and jq; the token needs read access to
# deployments and actions.

set -euo pipefail

SITE="${SITE:-https://qedsquare.com}"
LAG_MINUTES="${LAG_MINUTES:-60}"
QED_PRODUCTION="${QED_PRODUCTION:-held}"
PARKED_CLASSES="${PARKED_CLASSES-XL}"
# A root's fault stays after this many attempts: MAX_ATTEMPTS in
# crates/qed-core/src/db/library_replay.rs (scripts/tests/test_check_production.py compares them).
REPLAY_ATTEMPTS=3
now="${NOW:-$(date -u +%s)}"
[[ "$QED_PRODUCTION" == held || "$QED_PRODUCTION" == live ]] || {
  echo "FAIL: QED_PRODUCTION is '$QED_PRODUCTION'; use held or live" >&2
  exit 2
}

say() {
  echo "$*"
  [[ -z "${GITHUB_STEP_SUMMARY:-}" ]] || echo "$*" >>"$GITHUB_STEP_SUMMARY"
}

problem() {
  if [[ "$QED_PRODUCTION" == held ]]; then
    say "held: $* QED is held in stubbi/cloud, so this does not fail."
    exit 0
  fi
  say "FAIL: $*"
  exit 1
}

# What the checks found; `finish` fails once with all of it.
problems=()
found() {
  problems+=("$*")
}
finish() {
  ((${#problems[@]} == 0)) || problem "${problems[*]}"
  exit 0
}

version="$(curl -fsS --max-time 10 --retry 2 "$SITE/api/v1/version" 2>/dev/null)" ||
  problem "$SITE/api/v1/version does not answer."
running="$(jq -r '.commit // empty' <<<"$version" 2>/dev/null || true)"
[[ "$running" =~ ^[0-9a-f]{40}$ ]] ||
  problem "$SITE/api/v1/version names no commit: $(head -c 200 <<<"$version")"

healthy=" and its database health check passes"
curl -fsS --max-time 10 --retry 2 "$SITE/healthz" >/dev/null 2>&1 || {
  healthy=""
  found "$SITE/healthz does not answer successfully. Check the web service and database."
}

# One line for each way production has stopped working through its queue.
stalls() {
  jq -r --argjson now "$now" --arg site "$SITE" --arg parked_classes "$PARKED_CLASSES" \
    --argjson attempts "$REPLAY_ATTEMPTS" '
  def at: if . == null then null else fromdateiso8601 end;
  ($parked_classes | split(",") | map(select(. != ""))) as $parked
  | [.library_replays[]? | select(.in_use == true)] as $used
  | (
      (select(.queue.verify != null and .runs != null)
        | ([.queue.verify.classes[] | select(.cost_class | IN($parked[]) | not) | .ready] | add // 0) as $ready
        | (.runs.last_finished_at | at) as $last
        | [$used[] | select((.current.sealed | not) and ([.current.roots[]? | select(.state == "fail")] | length) == 0)
           | .environment] as $pending
        | select($ready > 0 and ($last == null or $now - $last > 7200))
        | "\($ready) verify jobs are ready, and no run of any visibility has ended with a result"
          + (if $last == null then " yet." else " since \(.runs.last_finished_at), over 2 hours ago." end)
          + (if .queue.verify.held > 0 and ($pending | length) > 0 then
               " \(.queue.verify.held) verify jobs are held for the library replay of \($pending | join(", ")), which keeps a run for its roots: with room for one run, no verify job runs until the replay ends."
             else "" end)
          + " Check the worker log, worker_starts and runs in \($site)/api/v1/status, and the Jobs in qed-verify."),
      ($used[] | select(.current.sealed | not) | .environment as $env
        | ([.current.roots[]? | select(.state == "fail") | .count] | add // 0) as $failed
        | ([.current.not_passed[]? | select(.state == "fault" and .attempts >= $attempts)] | first) as $stuck
        | ([.current.not_passed[]? | select(.started_at != null)] | min_by(.started_at)) as $oldest
        | if $failed > 0 then
            "The library replay of \($env) cannot end in a set: \($failed) of its roots failed, and no run in the environment lists (ADR 0048)."
          elif $stuck != null then
            "The library replay of \($env) is stuck: root \($stuck.root) faulted on each of its \($stuck.attempts) attempts (\(($stuck.reason // "no reason recorded")[:200])). No set can be sealed, and no run in the environment lists (ADR 0048)."
          elif $oldest != null and $now - ($oldest.started_at | at) > 86400 then
            "The library replay of \($env) has been pending for over 24 hours: root \($oldest.root) is \($oldest.state) and has not passed since its last run started at \($oldest.started_at). Verify jobs of the environment stay held while it is pending."
          else empty end),
      (select(.worker_starts != null)
        | [.worker_starts.first_seen[] | at | select(. > $now - 7200)] as $s
        | ([$s[] as $a | [$s[] | select(. >= $a and . < $a + 3600)] | length] + [.worker_starts.last_hour]
           | max) as $most
        | select($most > 4)
        | "\($most) worker processes started within an hour (limit 4). Each start abandons the runs under way. Check the qed-worker pod for restarts and its last state (OOMKilled, a failed liveness probe) and its log.")
    )
'
}

if ! status="$(curl -fsS --max-time 20 --retry 2 "$SITE/api/v1/status" 2>/dev/null)"; then
  found "$SITE/api/v1/status does not answer. Check the web service's log and the database."
elif ! stalled="$(stalls <<<"$status")"; then
  found "$SITE/api/v1/status answered with something the check cannot read: $(head -c 200 <<<"$status")"
else
  while IFS= read -r line; do
    [[ -z "$line" ]] || found "$line"
  done <<<"$stalled"
  if jq -e '.runs != null and .queue.verify != null and .worker_starts != null
            and all(.library_replays[]?; has("in_use"))' <<<"$status" >/dev/null; then
    say "$([[ -z "$stalled" ]] && echo ok || echo status): $(jq -r '
      "runs in the last hour: \(.runs.last_hour.pass) pass, \(.runs.last_hour.fail) fail, \(.runs.last_hour.fault) fault, \(.runs.last_hour.abandoned) abandoned;"
      + " \(.runs.running) running; verify jobs: \(.queue.verify.ready) ready, \(.queue.verify.held) held, \(.queue.verify.delayed) delayed;"
      + " \(.worker_starts.last_day) worker starts in the last day;"
      + " library images in use: \([.library_replays[] | select(.in_use)] | length) of \(.library_replays | length)."' <<<"$status")"
  else
    say "note: $SITE/api/v1/status has no run counts, verify jobs, worker starts or replay use in this release, so the check cannot tell whether runs have stalled or which library replays the worker still runs."
  fi
fi

# Whether production runs main's latest release.
freshness() {
  local last released written age
  last="$(bash "$(dirname "${BASH_SOURCE[0]}")/last-deploy.sh" image-handoff images.yaml success)" || {
    found "Unable to read the releases recorded in image-handoff."
    return
  }
  if [[ -z "$last" ]]; then
    say "ok: production runs ${running:0:7}$healthy. The Images workflow has not handed off a release yet, so release freshness cannot be compared."
    return
  fi
  read -r _ released written <<<"$last"
  age=$(((now - $(date -u -d "$written" +%s)) / 60))
  if [[ "$running" == "$released" ]]; then
    say "ok: production runs ${running:0:7}, main's latest release, handed off $age minutes ago."
  elif git merge-base --is-ancestor "$released" "$running" 2>/dev/null; then
    say "ok: production runs ${running:0:7}, which is later than the last recorded release ${released:0:7}."
  elif ((age < LAG_MINUTES)); then
    say "ok: production runs ${running:0:7}; ${released:0:7} was handed off $age minutes ago and has until $LAG_MINUTES minutes."
  else
    found "production runs ${running:0:7}, but main's latest release ${released:0:7} was handed off $age minutes ago (limit $LAG_MINUTES). Look at the hand-off pull request in stubbi/cloud, its CI, the merge train and the Deploy workflow (docs/deployment.md)."
  fi
}

freshness
finish
