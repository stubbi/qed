#!/usr/bin/env bash
# Qualify native publication against a QED deployment with two test accounts.
set -euo pipefail

usage() {
    printf '%s\n' \
        'Usage: scripts/smoke-native-release.sh SERVER AUTHOR_TOKEN_FILE OTHER_TOKEN_FILE PROJECT PROOF.lean' \
        'Use test accounts and a proof that you intend to publish on the target server.' \
        'QED_BIN and QED_WAIT_SECONDS override the CLI path and the 600-second timeout.'
}

if [[ ${1:-} == --help ]]; then
    usage
    exit 0
fi
if [[ $# != 5 ]]; then
    usage >&2
    exit 2
fi

server=$1
author_token=$2
other_token=$3
project=$4
source=$5
qed_bin=${QED_BIN:-qed}
wait_seconds=${QED_WAIT_SECONDS:-600}
if ! [[ $wait_seconds =~ ^[1-9][0-9]{0,5}$ ]]; then
    echo "QED_WAIT_SECONDS must be a positive integer of at most six digits." >&2
    exit 2
fi

for file in "$author_token" "$other_token" "$source"; do
    if [[ ! -r $file ]]; then
        printf 'Could not read %s\n' "$file" >&2
        exit 2
    fi
done

scratch=$(mktemp -d "${TMPDIR:-/tmp}/qed-native-smoke.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
qed=( "$qed_bin" --server "$server" )
author=( "${qed[@]}" --token-file "$author_token" )
other=( "${qed[@]}" --token-file "$other_token" )

assert_private() {
    if "${other[@]}" status "$draft" --json > "$scratch/other.out" 2> "$scratch/other.err"; then
        echo "The second account read the private draft." >&2
        return 1
    fi
    if ! grep -Eq '^qed: 404([ .]|$)' "$scratch/other.err"; then
        echo "QED did not return 404 to the second account. Check that its token is active." >&2
        return 1
    fi
}

draft_reply=$("${author[@]}" push --project "$project" "$source" --json)
draft=$(jq -er '.id' <<< "$draft_reply")
revision=$(jq -er '.revision' <<< "$draft_reply")
repeat=$("${author[@]}" push --project "$project" "$source" --json)
if [[ $(jq -er '.id' <<< "$repeat") != "$draft" ]]; then
    echo "Repeating an upload produced another draft." >&2
    exit 1
fi
assert_private

deadline=$((SECONDS + wait_seconds))
while :; do
    situation=$("${author[@]}" status "$draft" --json)
    case $(jq -er '.state' <<< "$situation") in
        verified)
            verification=$(jq -er '.verification_id' <<< "$situation")
            break
            ;;
        failed|skipped|parked)
            jq -r '.reason // .state' <<< "$situation" >&2
            exit 1
            ;;
    esac
    if (( SECONDS >= deadline )); then
        printf 'Timed out waiting for draft %s. Last state %s.\n' "$draft" "$(jq -er '.state' <<< "$situation")" >&2
        exit 1
    fi
    sleep 3
done

published=$("${author[@]}" publish "$draft" --verification "$verification" --json)
release=$(jq -er '.id' <<< "$published")
url=$(jq -er '.release_url' <<< "$published")
# The advertised URL uses QED's canonical origin even through a port-forward.
"${qed[@]}" clone "$release" "$scratch/released"
cmp -- "$source" "$scratch/released/Proof.lean"
assert_private
printf 'Draft %s passed verification %s.\n' "$draft" "$verification"
printf 'Downloaded exact Lean bytes for revision %s from release %s (%s)\n' "$revision" "$release" "$url"
