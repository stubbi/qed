#!/usr/bin/env bash
#
# Prints, as a JSON list, the newest run of each workflow on a commit for one event, optionally
# only runs created before a time, from a selected head branch, and for a workflow file.
# It fails when GitHub's answer is incomplete or malformed.
#
#   scripts/workflow-runs.sh <owner/repo> <commit> <event> [<created before, RFC 3339>] [<head branch>] [<workflow file>]
#
# Taken from stubbi/cloud's scripts/workflow-runs.sh.

set -euo pipefail

repo="$1"
head="$2"
event="$3"
merged_at="${4:-}"
branch="${5:-}"
workflow="${6:-}"

# Combining head_sha and event can omit runs. Check the event after discovery.
gh api --paginate "repos/$repo/actions/runs?head_sha=$head&per_page=100" |
  jq -s --arg head "$head" --arg event "$event" --arg merged "$merged_at" \
    --arg branch "$branch" --arg workflow "$workflow" '
    def nonempty_string: type == "string" and length > 0;
    def integer: type == "number" and floor == .;
    def incomplete: error("Workflow run history is invalid or incomplete");
    # GitHub timestamps have second precision. The run number increases within
    # one workflow and stays fixed on a rerun. API order can change between reads.
    def newest:
      (map(.created_at) | max) as $latest
      | map(select(.created_at == $latest))
      | if length == 1 then .[0]
        elif any(.[]; (.workflow_id | integer | not) or .workflow_id <= 0
                      or (.run_number | integer | not) or .run_number <= 0)
          or (unique_by(.workflow_id) | length) != 1
          or (unique_by(.run_number) | length) != length
        then incomplete
        else max_by(.run_number) end;

    if length == 0 or any(.[];
      type != "object" or (.total_count | integer | not)
      or .total_count < 0 or .total_count > 1000
      or (.workflow_runs | type != "array")
    ) then incomplete else . end
    | .[0].total_count as $total
    | if any(.[]; .total_count != $total) then incomplete else . end
    | [.[].workflow_runs[]] as $runs
    | if any($runs[];
      type != "object" or (.id | integer | not) or .id <= 0
      or (.name | nonempty_string | not)
      or (.head_sha | nonempty_string | not)
      or (.event | nonempty_string | not)
      or (.status | nonempty_string | not)
      or (.conclusion != null and (.conclusion | type != "string"))
      or (.created_at | type != "string")
      or (.created_at | test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$") | not)
    ) then incomplete else . end
    | if ($runs | unique_by(.id) | length) != $total
      or ($runs | length) != $total then incomplete else . end
    | $runs
    | map(select(.head_sha == $head and .event == $event
      and ($merged == "" or .created_at <= $merged)
      and ($branch == "" or .head_branch == $branch)
      and ($workflow == "" or .path == $workflow
        or ($branch != "" and (.path == ($workflow + "@" + $branch)
          or .path == ($workflow + "@refs/heads/" + $branch))))))
    | group_by(.name) | map(newest)'
