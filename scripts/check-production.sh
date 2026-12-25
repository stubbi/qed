#!/usr/bin/env bash
#
# Checks the public version and database health even before the first image hand-off, then
# whether production works through its queue, then whether it keeps up with main's latest release.
#
# From $SITE/api/v1/status it finds verify jobs that have been ready for over two hours while no
# run of any visibility ended with a result in two hours. QED no longer holds a job for a library
# replay (ADR 0058); a job an older release held is not ready until a worker starts and lets it go,
# and the report names such jobs. Jobs of the cost classes in PARKED_CLASSES (comma-separated; XL
# when unset, the class QED_CLASSES parks in stubbi/cloud) never run, so they do not count as
# ready. With PARKED_BATCH=on (off when unset) all batch work is parked on purpose: only verify jobs
# a person waits for (queue.verify.interactive) are judged, here and for the worker's claims below,
# and one hour is the limit for both. A release whose status lacks these fields is reported and not
# judged. Worker restarts are not judged here (docs/operations.md, "No run ends"). When
# verification work is active after the release grace, a recent worker claim must name the revision
# advertised by /api/v1/version.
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
# deployments and actions. The log check uses Python 3 and OpenSSL 3 or later.

set -euo pipefail

SITE="${SITE:-https://qedsquare.com}"
LAG_MINUTES="${LAG_MINUTES:-60}"
QED_PRODUCTION="${QED_PRODUCTION:-held}"
PARKED_CLASSES="${PARKED_CLASSES-XL}"
PARKED_BATCH="${PARKED_BATCH:-off}"
# How long an interactive verify job may be ready before PARKED_BATCH=on judges it.
INTERACTIVE_SECS=3600
now="${NOW:-$(date -u +%s)}"
[[ "$QED_PRODUCTION" == held || "$QED_PRODUCTION" == live ]] || {
  echo "FAIL: QED_PRODUCTION is '$QED_PRODUCTION'; use held or live" >&2
  exit 2
}
[[ "$PARKED_BATCH" == on || "$PARKED_BATCH" == off ]] || {
  echo "FAIL: PARKED_BATCH is '$PARKED_BATCH'; use on or off" >&2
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

# A line when production has stopped working through its queue.
stalls() {
  jq -r --argjson now "$now" --arg site "$SITE" --arg parked_classes "$PARKED_CLASSES" \
    --arg parked_batch "$PARKED_BATCH" --argjson interactive_secs "$INTERACTIVE_SECS" '
  def at: if . == null then null else fromdateiso8601 end;
  ($parked_classes | split(",") | map(select(. != ""))) as $parked
  | select(.queue.verify != null and .runs != null)
  | (if $parked_batch == "on" then
       .queue.verify.interactive | select(. != null)
       | {ready, oldest: .oldest_ready_since, what: "interactive verify jobs",
          limit: $interactive_secs, over: "1 hour"}
     else
       [.queue.verify.classes[] | select(.cost_class | IN($parked[]) | not)]
       | {ready: ([.[].ready] | add // 0),
          oldest: ([.[] | select(.ready > 0 and .oldest_ready_since != null) | .oldest_ready_since]
                   | min_by(at)),
          what: "verify jobs", limit: 7200, over: "2 hours"}
     end) as {$ready, $oldest, $what, $limit, $over}
  | (.runs.last_finished_at | at) as $last
  | select($ready > 0 and $oldest != null and $now - ($oldest | at) > $limit
           and ($last == null or $now - $last > $limit))
  | "\($ready) \($what) are ready, the oldest since \($oldest), and no run of any visibility has ended with a result"
    + (if $last == null then " yet." else " since \(.runs.last_finished_at), over \($over) ago." end)
    + (if .queue.verify.held > 0 then
         " \(.queue.verify.held) verify jobs are still held for a library replay, which QED no longer runs (ADR 0058): a worker that starts lets them go, and each is due when its hold runs out at the latest."
       else "" end)
    + " Check the worker log, worker_starts and runs in \($site)/api/v1/status, and the Jobs in qed-verify."
'
}

status=""
if ! status="$(curl -fsS --max-time 20 --retry 2 "$SITE/api/v1/status" 2>/dev/null)"; then
  found "$SITE/api/v1/status does not answer. Check the web service's log and the database."
elif ! stalled="$(stalls <<<"$status")"; then
  found "$SITE/api/v1/status answered with something the check cannot read: $(head -c 200 <<<"$status")"
else
  while IFS= read -r line; do
    [[ -z "$line" ]] || found "$line"
  done <<<"$stalled"
  if seq="$(env -u GH_TOKEN -u GITHUB_TOKEN python3 -I "$(dirname "${BASH_SOURCE[0]}")/check-log-head.py" "$SITE" <<<"$status")"; then
    say "ok: verified log entry $seq against the pinned production key."
  else
    found "$SITE signed log check failed. Check the latest signed head, its public entry and the pinned signing key."
  fi
  if jq -e '.runs.last_hour.ended != null and .queue.verify != null and .worker_starts != null' \
    <<<"$status" >/dev/null; then
    say "$([[ -z "$stalled" ]] && echo ok || echo status): $(jq -r '
      "runs in the last hour: \(.runs.last_hour.ended) ended (\(.runs.last_hour.public_pass) public pass, \(.runs.last_hour.public_fail) public fail, \(.runs.last_hour.fault) fault), \(.runs.last_hour.abandoned) abandoned;"
      + " \(.runs.running) running; verify jobs: \(.queue.verify.ready) ready, \(.queue.verify.held) held, \(.queue.verify.delayed) delayed;"
      + " \(.worker_starts.last_day) worker starts in the last day."' <<<"$status")"
  else
    say "note: $SITE/api/v1/status has no run counts, verify jobs or worker starts in this release, so the check cannot tell whether runs have stalled."
  fi
  [[ "$PARKED_BATCH" == off ]] || say "note: batch work is parked (PARKED_BATCH=on). $(jq -r '
    .queue.verify.interactive
    | if . == null then "This release does not count interactive verify jobs, so the check cannot judge them or the worker revision."
      else "Only interactive verify jobs are judged: \(.ready) ready." end' <<<"$status")"
fi

# Whether production runs main's latest release.
handoff_age=""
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
  handoff_age="$age"
  if [[ "$running" == "$released" ]]; then
    say "ok: production runs ${running:0:7}, main's latest release, handed off $age minutes ago."
  elif git merge-base --is-ancestor "$released" "$running" 2>/dev/null; then
    handoff_age=""
    say "ok: production runs ${running:0:7}, which is later than the last recorded release ${released:0:7}."
  elif ((age < LAG_MINUTES)); then
    say "ok: production runs ${running:0:7}; ${released:0:7} was handed off $age minutes ago and has until $LAG_MINUTES minutes."
  else
    found "production runs ${running:0:7}, but main's latest release ${released:0:7} was handed off $age minutes ago (limit $LAG_MINUTES). Look at the hand-off pull request in stubbi/cloud, its CI, the merge train and the Deploy workflow (docs/deployment.md)."
  fi
}

freshness

# Whether the advertised build has recently claimed any job during verification activity.
# A worker record remains visible for a day, so only a claim inside the release grace is evidence
# that the deployed build is taking work. Idle systems and a rollout inside its grace are not
# judged. The image revision is seven hex digits; release worker IDs include its first twelve.
worker_revision() {
  local active image revision recent
  [[ -n "$status" ]] || return 0
  active="$(jq -r --argjson now "$now" --arg parked_classes "$PARKED_CLASSES" \
    --arg parked_batch "$PARKED_BATCH" --argjson interactive_secs "$INTERACTIVE_SECS" '
    def count: type == "number" and . >= 0 and . == floor;
    ($parked_classes | split(",") | map(select(. != ""))) as $parked
    | if .queue.verify == null or .runs == null or .workers == null then "unknown"
      elif (.queue.verify.classes | type) != "array" or (.workers | type) != "array"
        or ((.queue.verify.ready | count) | not) or ((.runs.running | count) | not)
        or any(.queue.verify.classes[];
          (.cost_class | type) != "string" or ((.ready | count) | not))
        then "malformed"
      elif $parked_batch == "on" and .queue.verify.interactive == null then "unknown"
      elif $parked_batch == "on" and (.queue.verify.interactive
        | (.ready | count | not) or (.ready > 0) != (.oldest_ready_since != null))
        then "malformed"
      else ([.queue.verify.classes[].ready] | add // 0) as $all_ready
        | (if $parked_batch == "on" then
             .queue.verify.interactive
             | if .ready > 0 and $now - (.oldest_ready_since | fromdateiso8601) > $interactive_secs
               then .ready else 0 end
           else
             [.queue.verify.classes[]
              | select(.cost_class | IN($parked[]) | not)
              | .ready] | add // 0
           end) as $runnable_ready
        | if $all_ready != .queue.verify.ready then "malformed"
          elif $runnable_ready > 0 then "yes"
          elif .runs.running > 0 then "running"
          else "no"
          end
      end
  ' <<<"$status" 2>/dev/null || echo malformed)"
  if [[ "$active" == malformed ]]; then
    found "$SITE/api/v1/status has malformed run or verify-class counts, so the active worker revision cannot be checked."
    return 0
  fi
  [[ "$active" == yes || "$active" == running ]] || return 0
  [[ -n "$handoff_age" ]] || {
    say "note: verification work is active, but no image hand-off records its rollout age, so the advertised worker revision cannot be judged."
    return 0
  }
  if ((handoff_age < LAG_MINUTES)); then
    say "ok: verification work is active; the advertised worker has until the $LAG_MINUTES-minute release grace ends to claim it."
    return 0
  fi

  image="$(jq -r '.images.worker // empty' <<<"$version" 2>/dev/null || true)"
  if [[ "$image" =~ :main-[0-9]{14}-([0-9a-f]{7})(@sha256:[0-9a-f]{64})?$ ]]; then
    revision="${BASH_REMATCH[1]}"
  else
    found "$SITE/api/v1/version does not advertise a worker image with a source revision while verification work is active: ${image:-none}."
    return 0
  fi
  recent="$(jq -r --arg revision "$revision" --argjson since "$((now - LAG_MINUTES * 60))" \
    --argjson until "$((now + 300))" '
    [.workers[]
      | select((.name // "") | test("^worker-" + $revision + "[0-9a-f]{5}-"))
      | select(.last_locked_at != null
               and (.last_locked_at | fromdateiso8601) >= $since
               and (.last_locked_at | fromdateiso8601) <= $until)]
    | length
  ' <<<"$status" 2>/dev/null || true)"
  if [[ "$recent" =~ ^[1-9][0-9]*$ ]]; then
    say "ok: worker revision $revision claimed work within the last $LAG_MINUTES minutes."
  elif [[ "$active" == running ]] && jq -e --arg revision "$revision" --argjson since "$((now - LAG_MINUTES * 60))" '
    any(.workers[]; .name | test("^worker-" + $revision + "[0-9a-f]{5}-"))
    and all(.workers[]; (.last_locked_at | fromdateiso8601) < $since)
  ' <<<"$status" >/dev/null 2>&1; then
    say "note: only running work remains and all claims predate the window. Claim times cannot establish the current worker revision."
  else
    found "verification work is active, but no worker ID for advertised revision $revision claimed work in the last $LAG_MINUTES minutes. Check the worker rollout and logs."
  fi
}

worker_revision
finish
