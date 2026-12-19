#!/usr/bin/env bash
# Build a library-only image from a reviewed recipe and a signed verifier.
# Run in the main Library images workflow; it prints the immutable digest.
set -euo pipefail
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 2; }
[[ $# == 3 || $# == 4 || $# == 5 ]] || fail 'usage: build-library-image.sh <id> <verify digest> <commit> [repack_existing] [resume_failed_repack]'
id="$1"; verify="$2"; commit="$3"; repack="${4:-false}"; resume="${5:-false}"
[[ "$repack" == true || "$repack" == false ]] || fail 'repack_existing must be true or false'
[[ "$resume" == true || "$resume" == false ]] || fail 'resume_failed_repack must be true or false'
[[ "$resume" != true || "$repack" == true ]] || fail 'resume requires repack_existing'
[[ "$id" =~ ^[a-z0-9][a-z0-9.-]{1,78}[a-z0-9]$ && "$id" != *..* && -f "deploy/environments/$id/inputs.sh" ]] || fail 'unknown reviewed recipe'
[[ "$verify" =~ ^ghcr\.io/stubbi/qed-verify@sha256:[0-9a-f]{64}$ ]] || fail 'pin the verifier by digest'
[[ "$commit" =~ ^[0-9a-f]{40}$ && "$(git rev-parse HEAD)" == "$commit" ]] || fail 'checkout must match commit'
[[ -z "$(git status --porcelain --untracked-files=all)" ]] || fail 'build a clean tree'
[[ "${GITHUB_ACTIONS:-}" == true && "${GITHUB_REPOSITORY:-}" == stubbi/qed && "${GITHUB_REF:-}" == refs/heads/main && "${GITHUB_EVENT_NAME:-}" == workflow_dispatch ]] || fail 'build only in the main manual workflow'
verify_identity=(
  --certificate-identity https://github.com/stubbi/qed/.github/workflows/images.yaml@refs/heads/main
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
  --certificate-github-workflow-repository stubbi/qed
  --certificate-github-workflow-ref refs/heads/main
)
cosign verify "${verify_identity[@]}" "$verify" >&2
args=(-f deploy/environment/Dockerfile --build-arg "ENVIRONMENT_ID=$id")
if [[ "$repack" == true ]]; then
  [[ "$id" == v4.33.1-fc-9097e2f9 ]] || fail 'this recipe has no approved repack'
  # Only ADR 0032's layout change is covered by this repack. A new recipe needs
  # a source build. The old digest is from successful source build 47743341280.
  git diff --quiet c65359161baff91b5082e75e1731e4a58e78e5c3 "$commit" -- \
    deploy/environment/Dockerfile deploy/environment/Dockerfile.dockerignore deploy/environments || fail 'recipe changed since ADR 0032'
  source_library=ghcr.io/stubbi/qed-env@sha256:55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6
  source_verify=ghcr.io/stubbi/qed-verify@sha256:536049c8aabe75c653f6b608d156c3b640715a26862dbf0987e3adff01cfbb11
  source_identity=(
    --certificate-identity https://github.com/stubbi/qed/.github/workflows/library-images.yaml@refs/heads/main
    --certificate-oidc-issuer https://token.actions.githubusercontent.com
    --certificate-github-workflow-repository stubbi/qed
    --certificate-github-workflow-ref refs/heads/main
    --certificate-github-workflow-sha 3806fb83ecaf3dcba09f975f56f3d8b927de472e
  )
  cosign verify "${source_identity[@]}" "$source_library" >&2
  cosign verify-attestation --type spdxjson "${source_identity[@]}" "$source_library" >&2
  cosign verify "${verify_identity[@]}" "$source_verify" >&2
  args=(-f deploy/environment/Repack.Dockerfile
        --build-arg "QED_SOURCE_LIBRARY=$source_library" --build-arg "QED_SOURCE_VERIFY=$source_verify")
  pack_args=(--target packed --label "so.qed.repack.source=$source_library")
else
  pack_args=()
fi
tag="$id-main-$(date -u +%Y%m%d%H%M%S)-${commit:0:7}"
image=ghcr.io/stubbi/qed-env
if [[ "$resume" == true ]]; then
  # Only the immutable unsigned candidate actually pushed by run 47984748391
  # is eligible. Its first qualification stopped at an unreadable compiler
  # file. Check its exact provenance labels and run both offline checks anew.
  previous_commit=fcec8c6f47d25c462e084820823b75a17adbb546
  previous_verify=ghcr.io/stubbi/qed-verify@sha256:db04094b6aacbec03908f59eac2751a13c54ffd972f3a0e8adaff8d296f64fae
  [[ "$verify" == "$previous_verify" ]] || fail 'resume requires the original verifier digest'
  git diff --quiet "$previous_commit" "$commit" -- \
    deploy/environments deploy/environment/Repack.Dockerfile.dockerignore || fail 'resume recipe changed'
  digest=sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef
  docker buildx imagetools inspect --format '{{json .Image}}' "$image@$digest" | \
    jq -e --arg base "$previous_verify" --arg revision "$previous_commit" --arg source "$source_library" \
      '.architecture == "amd64" and .os == "linux" and
       .config.Labels["org.opencontainers.image.base.name"] == $base and
       .config.Labels["org.opencontainers.image.revision"] == $revision and
       .config.Labels["org.opencontainers.image.source"] == "https://github.com/stubbi/qed" and
       .config.Labels["org.opencontainers.image.version"] == "v4.33.1-fc-9097e2f9-main-20261208041605-fcec8c6" and
       .config.Labels["so.qed.repack.source"] == $source' >/dev/null || fail 'resume candidate identity differs'
  printf 'Resuming qualification of %s from run 47984748391\n' "$digest" >&2
else
  metadata="$(mktemp)"
  trap 'rm -f "$metadata"' EXIT
  # Preserve Lake's source/build timestamp ordering; the digest binds the exact
  # completed build. Do not rewrite all timestamps in the published environment.
  docker buildx build --progress plain --platform linux/amd64 \
    "${args[@]}" "${pack_args[@]}" --provenance=false --sbom=false \
    --build-arg "QED_VERIFY_IMAGE=$verify" \
    --label org.opencontainers.image.source=https://github.com/stubbi/qed \
    --label "org.opencontainers.image.revision=$commit" \
    --label "org.opencontainers.image.version=$tag" \
    --label "org.opencontainers.image.base.name=$verify" \
    --metadata-file "$metadata" \
    --output "type=image,name=$image:$tag,push=true,oci-mediatypes=true,compression=zstd,compression-level=3" . >&2
  digest="$(jq -er '."containerimage.digest"' "$metadata")"
  [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || fail 'missing pushed digest'
fi

if [[ "$repack" == true ]]; then
  # The pushed digest is still unsigned. Compare the actual packaged image
  # read-only against its source and run the unprivileged Lake checks before signing.
  docker buildx build --progress plain --platform linux/amd64 \
    "${args[@]}" --target qualify --no-cache-filter qualify --output type=cacheonly \
    --build-arg "QED_VERIFY_IMAGE=$verify" --build-arg "QED_CANDIDATE_IMAGE=$image@$digest" . >&2
  for ref in "$source_library" "$image@$digest"; do
    size=$(docker buildx imagetools inspect --raw "$ref" | jq -er '[.layers[].size] | add')
    printf 'Compressed layer bytes (%s): %s\n' "$ref" "$size" >&2
  done
fi
printf '%s\n' "$digest"
