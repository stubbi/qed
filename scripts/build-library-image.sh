#!/usr/bin/env bash
# Builds a library-only image from a reviewed recipe and a signed verifier, in the jobs of one
# Library images run on main (ADR 0020). Each phase runs in a job of its own on a fresh runner and
# passes files to the next only through the run's own artifacts, in $RUNNER_TEMP/library.
#
#   build-library-image.sh base <id> <verify digest> <commit> <shards>
#       Fetches the pinned sources, the one step with a network, and builds the base offline.
#       Writes workspace.tar.zst.
#   build-library-image.sh shard <id> <verify digest> <commit> <shards> <shard>
#       Restores workspace.tar.zst and builds one shard of the problem modules offline. Writes
#       shard-<shard>.tar.zst with the outputs of that shard's modules and nothing else.
#   build-library-image.sh publish <id> <verify digest> <commit> <shards>
#       Restores workspace.tar.zst, adds shards/shard-<k>.tar.zst for every shard, checks offline
#       that together they are the whole build, then builds and pushes the image. Prints its
#       digest.
#
# The recipe's scripts run in the verifier image by digest as 65534:65534, at /opt/env/<id>, the
# path the image keeps, so Lake's traces stay valid.
set -euo pipefail
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 2; }
usage='usage: build-library-image.sh base|shard|publish <id> <verify digest> <commit> <shards> [<shard>]'
[[ $# == 5 || $# == 6 ]] || fail "$usage"
phase="$1"; id="$2"; verify="$3"; commit="$4"; shards="$5"; shard="${6:-}"
[[ "$shards" =~ ^[1-9][0-9]?$ ]] || fail 'the number of shards must be 1 to 99'
case "$phase:$#" in
  base:5 | publish:5) ;;
  shard:6) if ! [[ "$shard" =~ ^(0|[1-9][0-9]?)$ ]] || ((shard >= shards)); then fail "shard $shard of $shards"; fi ;;
  *) fail "$usage" ;;
esac
[[ "$id" =~ ^[a-z0-9][a-z0-9.-]{1,78}[a-z0-9]$ && "$id" != *..* && -f "deploy/environments/$id/inputs.sh" ]] || fail 'unknown reviewed recipe'
[[ "$verify" =~ ^ghcr\.io/stubbi/qed-verify@sha256:[0-9a-f]{64}$ ]] || fail 'pin the verifier by digest'
[[ "$commit" =~ ^[0-9a-f]{40}$ && "$(git rev-parse HEAD)" == "$commit" ]] || fail 'checkout must match commit'
[[ -z "$(git status --porcelain --untracked-files=all)" ]] || fail 'build a clean tree'
[[ "${GITHUB_ACTIONS:-}" == true && "${GITHUB_REPOSITORY:-}" == stubbi/qed && "${GITHUB_REF:-}" == refs/heads/main && "${GITHUB_EVENT_NAME:-}" == workflow_dispatch ]] || fail 'build only in the main manual workflow'

# Node.js is a build-only tool for the pinned ProofWidgets source: the official linux-x64
# archive, checked before unpacking. It stays outside /opt/env, so it is not in the image.
NODE_URL=https://nodejs.org/dist/v22.23.5/node-v22.23.5-linux-x64.tar.gz
NODE_SHA256=c54118104acc524633b5abe106bbf44a53126ec8b4e5fa105cb92b5d7de8a1a1

recipe="$PWD/deploy/environments/$id"
root="/opt/env/$id"
work="${RUNNER_TEMP:?}/library"
# Read, not sourced: the recipe's inputs set HOME and PATH for the build container.
shard_dir="$(sed -n 's/^SHARD_DIR=\([A-Za-z0-9_]*\)$/\1/p' "$recipe/inputs.sh")"
[[ -n "$shard_dir" ]] || fail 'the recipe names no SHARD_DIR'

shards_tool=(python3 -I scripts/library-shards.py)

cosign verify \
  --certificate-identity https://github.com/stubbi/qed/.github/workflows/images.yaml@refs/heads/main \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-github-workflow-repository stubbi/qed \
  --certificate-github-workflow-ref refs/heads/main "$verify" >&2
docker pull --quiet "$verify" >&2

# Runs a shell command in the verifier as the build user, with the recipe read-only and the
# environment directory mounted at its own path: in_verifier <docker options>... -- <command>.
in_verifier() {
  local options=()
  while [[ "$1" != -- ]]; do options+=("$1"); shift; done
  docker run --rm --user 65534:65534 --cap-drop ALL --security-opt no-new-privileges \
    --entrypoint /bin/sh --workdir "$root" \
    --volume "$recipe:/recipe:ro" --volume "$root:$root" "${options[@]}" "$verify" -c "$2" >&2
}

# The archives keep owners, modes and modification times to the nanosecond (pax headers).
pack() {
  local archive="$1"; shift
  sudo tar --create --format=posix --numeric-owner --use-compress-program='zstd -T0 -3' \
    --file "$archive" --directory /opt/env "$@"
}
unpack() {
  sudo tar --extract --numeric-owner --same-owner --same-permissions --use-compress-program=zstd \
    --file "$1" --directory /opt/env "${@:2}"
}
restore() {
  [[ ! -e /opt/env ]] || fail '/opt/env exists; start from a fresh runner'
  sudo install -d -m 0755 /opt/env
  unpack "$work/workspace.tar.zst"
  rm -f "$work/workspace.tar.zst"
  [[ "$(ls -A /opt/env)" == "$id" ]] || fail 'the workspace archive holds another environment'
}

# BuildKit reads the image's files as the runner user.
readable() {
  local hidden
  hidden="$(sudo find "$root" \( \( -type d ! -perm -o=rx \) -o \( ! -type d ! -type l ! -perm -o=r \) \) -print -quit)"
  [[ -z "$hidden" ]] || fail "not readable by others: $hidden"
}

mkdir -p "$work/plan"
case "$phase" in
base)
  [[ ! -e /opt/env ]] || fail '/opt/env exists; start from a fresh runner'
  sudo install -d -m 0755 /opt/env
  sudo install -d -o 65534 -g 65534 -m 0755 "$root" "$work/npm"
  curl -fsSL --retry 3 -o "$work/node.tar.gz" "$NODE_URL"
  echo "$NODE_SHA256  $work/node.tar.gz" | sha256sum --check --quiet -
  mkdir "$work/node"
  tar -xzf "$work/node.tar.gz" -C "$work/node" --strip-components=1
  rm "$work/node.tar.gz"
  node=(--volume "$work/npm:/tmp/qed-widget-npm-cache" --volume "$work/node:/opt/qed-build-node:ro")
  # The one networked step: reviewed sources and integrity-pinned npm packages.
  # shellcheck disable=SC2016 # expanded in the container
  in_verifier "${node[@]}" -- 'PATH=/opt/qed-build-node/bin:$PATH exec /bin/sh /recipe/fetch.sh'
  readable
  # Check the split before the long build, so a source that breaks it fails in minutes.
  "${shards_tool[@]}" plan "$root" "$shard_dir" "$shards" 0 >/dev/null
  "${shards_tool[@]}" base "$root" "$shard_dir" >"$work/plan/base.txt"
  # shellcheck disable=SC2016 # expanded in the container
  in_verifier --network=none "${node[@]}" --volume "$work/plan:/plan:ro" -- \
    'PATH=/opt/qed-build-node/bin:$PATH exec /bin/sh /recipe/build.sh base /plan/base.txt'
  pack "$work/workspace.tar.zst" "$id"
  ;;
shard)
  restore
  "${shards_tool[@]}" plan "$root" "$shard_dir" "$shards" "$shard" >"$work/plan/shard.txt"
  "${shards_tool[@]}" snapshot "$root" "$work/snapshot.json"
  in_verifier --network=none --volume "$work/plan:/plan:ro" -- 'exec /bin/sh /recipe/build.sh shard /plan/shard.txt'
  # Only the outputs of this shard's own modules leave the job.
  "${shards_tool[@]}" outputs "$root" "$shard_dir" "$shards" "$shard" "$work/snapshot.json" >"$work/outputs"
  pack "$work/shard-$shard.tar.zst" --no-recursion --null --verbatim-files-from --files-from "$work/outputs"
  ;;
publish)
  restore
  # Each file of a shard is an output of its own modules, from that shard alone, and not in the
  # base. Unpacking refuses to replace a file as a second check.
  "${shards_tool[@]}" union "$root" "$shard_dir" "$shards" "$work/shards"
  for ((k = 0; k < shards; k++)); do
    unpack "$work/shards/shard-$k.tar.zst" --keep-old-files
    rm -f "$work/shards/shard-$k.tar.zst"
  done
  in_verifier --network=none -- 'exec /bin/sh /recipe/build.sh final'
  [[ "$(find "$root" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort | paste -sd ' ')" == 'library.json workspace' ]] ||
    fail "$root must hold only library.json and workspace"
  readable
  # Room for BuildKit's copy of the library.
  docker image rm "$verify" >&2
  tag="$id-main-$(date -u +%Y%m%d%H%M%S)-${commit:0:7}"
  image=ghcr.io/stubbi/qed-env
  context="$(mktemp -d)"
  metadata="$(mktemp)"
  trap 'rm -rf "$context" "$metadata"' EXIT
  # Preserve Lake's source/build timestamp ordering; the digest binds the exact
  # completed build. Do not rewrite all timestamps in the published environment.
  docker buildx build --progress plain --platform linux/amd64 \
    -f deploy/environment/Dockerfile --provenance=false --sbom=false \
    --build-context "library=$root" --build-arg "ENVIRONMENT_ID=$id" \
    --label org.opencontainers.image.source=https://github.com/stubbi/qed \
    --label "org.opencontainers.image.revision=$commit" \
    --label "org.opencontainers.image.version=$tag" \
    --label "org.opencontainers.image.base.name=$verify" \
    --metadata-file "$metadata" \
    --output "type=image,name=$image:$tag,push=true,oci-mediatypes=true,compression=zstd,compression-level=3" "$context" >&2
  digest="$(jq -er '."containerimage.digest"' "$metadata")"
  [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || fail 'missing pushed digest'
  printf '%s\n' "$digest"
  ;;
esac
