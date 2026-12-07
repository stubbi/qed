#!/usr/bin/env bash
# Build a library-only image from a reviewed recipe and a signed verifier.
# Run in the main Library images workflow; it prints the immutable digest.
set -euo pipefail
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 2; }
[[ $# == 3 ]] || fail 'usage: build-library-image.sh <id> <verify digest> <commit>'
id="$1"; verify="$2"; commit="$3"
[[ "$id" =~ ^[a-z0-9][a-z0-9.-]{1,78}[a-z0-9]$ && "$id" != *..* && -f "deploy/environments/$id/inputs.sh" ]] || fail 'unknown reviewed recipe'
[[ "$verify" =~ ^ghcr\.io/stubbi/qed-verify@sha256:[0-9a-f]{64}$ ]] || fail 'pin the verifier by digest'
[[ "$commit" =~ ^[0-9a-f]{40}$ && "$(git rev-parse HEAD)" == "$commit" ]] || fail 'checkout must match commit'
[[ -z "$(git status --porcelain --untracked-files=all)" ]] || fail 'build a clean tree'
[[ "${GITHUB_ACTIONS:-}" == true && "${GITHUB_REPOSITORY:-}" == stubbi/qed && "${GITHUB_REF:-}" == refs/heads/main && "${GITHUB_EVENT_NAME:-}" == workflow_dispatch ]] || fail 'build only in the main manual workflow'
cosign verify \
  --certificate-identity https://github.com/stubbi/qed/.github/workflows/images.yaml@refs/heads/main \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-github-workflow-repository stubbi/qed \
  --certificate-github-workflow-ref refs/heads/main "$verify" >&2
tag="$id-main-$(date -u +%Y%m%d%H%M%S)-${commit:0:7}"
image=ghcr.io/stubbi/qed-env
metadata="$(mktemp)"
trap 'rm -f "$metadata"' EXIT
# Preserve Lake's source/build timestamp ordering; the digest binds the exact
# completed build. Do not rewrite all timestamps in the published environment.
docker buildx build --progress plain --platform linux/amd64 \
  -f deploy/environment/Dockerfile --provenance=false --sbom=false \
  --build-arg "QED_VERIFY_IMAGE=$verify" --build-arg "ENVIRONMENT_ID=$id" \
  --label org.opencontainers.image.source=https://github.com/stubbi/qed \
  --label "org.opencontainers.image.revision=$commit" \
  --label "org.opencontainers.image.version=$tag" \
  --label "org.opencontainers.image.base.name=$verify" \
  --metadata-file "$metadata" \
  --output "type=image,name=$image:$tag,push=true,oci-mediatypes=true,compression=zstd,compression-level=3" . >&2
digest="$(jq -er '."containerimage.digest"' "$metadata")"
[[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || fail 'missing pushed digest'
printf '%s\n' "$digest"
