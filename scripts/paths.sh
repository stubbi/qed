# shellcheck shell=bash
#
# Path filters read the way a workflow's `paths` reads them. Sourced by scripts/check-merged-pr.sh
# and scripts/release-images.sh, so the gate and the choice of images agree on what changed.

# A path filter of a workflow trigger as a regular expression: ** crosses directories, * and ?
# do not.
filter_regex() {
  local glob="$1" regex="" i=0 c
  while ((i < ${#glob})); do
    c="${glob:i:1}"
    if [[ "${glob:i:3}" == '**/' ]]; then
      regex+='(.*/)?'
      i=$((i + 3))
      continue
    fi
    if [[ "${glob:i:2}" == '**' ]]; then
      regex+='.*'
      i=$((i + 2))
      continue
    fi
    case "$c" in
    '*') regex+='[^/]*' ;;
    '?') regex+='[^/]' ;;
    '.' | '+' | '(' | ')' | '{' | '}' | '[' | ']' | '|' | '^' | '$' | \\) regex+="\\$c" ;;
    *) regex+="$c" ;;
    esac
    i=$((i + 1))
  done
  printf '^%s$' "$regex"
}

# paths_changed <filters, one per line> <commit> <commit>
# Returns 0 when a file that differs between the two commits matches the filters, 1 when none
# does, and 2 when git cannot compare them. As in a workflow's paths filter, the last filter that
# matches a file decides, and `!` excludes. Without rename detection a file moved out of the paths
# counts as changed.
paths_changed() {
  local filters="$1" files file filter i matched
  local -a regexes=() negated=()
  while IFS= read -r filter; do
    [[ -n "$filter" ]] || continue
    regexes+=("$(filter_regex "${filter#!}")")
    if [[ "$filter" == '!'* ]]; then negated+=(1); else negated+=(0); fi
  done <<<"$filters"
  files="$(git diff --no-renames --name-only "$2" "$3")" || return 2
  while IFS= read -r file; do
    [[ -n "$file" ]] || continue
    matched=0
    for i in "${!regexes[@]}"; do
      if [[ "$file" =~ ${regexes[i]} ]]; then
        if ((negated[i])); then matched=0; else matched=1; fi
      fi
    done
    if ((matched)); then return 0; fi
  done <<<"$files"
  return 1
}
