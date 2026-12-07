#!/usr/bin/env bash
# The library image is independent of verifier releases, and has its own
# exact main-only workflow identity. Cloud admits only a reviewed signed digest.
set -euo pipefail
[[ $# == 2 ]] || exit 2
ref="$1"; commit="$2"
[[ "$ref" =~ ^ghcr\.io/stubbi/qed-env@sha256:[0-9a-f]{64}$ && "$commit" =~ ^[0-9a-f]{40}$ ]] || exit 2
[[ "${GITHUB_ACTIONS:-}" == true && "${GITHUB_REPOSITORY:-}" == stubbi/qed && "${GITHUB_REF:-}" == refs/heads/main && "${GITHUB_EVENT_NAME:-}" == workflow_dispatch ]] || exit 2
identity=https://github.com/stubbi/qed/.github/workflows/library-images.yaml@refs/heads/main
expected=(--certificate-identity "$identity" --certificate-oidc-issuer https://token.actions.githubusercontent.com --certificate-github-workflow-repository stubbi/qed --certificate-github-workflow-ref refs/heads/main --certificate-github-workflow-sha "$commit")
cosign sign --yes "$ref"
cosign verify "${expected[@]}" "$ref" >/dev/null
sbom="$(mktemp)"
trap 'rm -f "$sbom"' EXIT
syft scan "registry:$ref" --output "spdx-json=$sbom"
cosign attest --yes --type spdxjson --predicate "$sbom" "$ref"
cosign verify-attestation --type spdxjson "${expected[@]}" "$ref" >/dev/null
