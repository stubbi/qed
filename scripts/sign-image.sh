#!/usr/bin/env bash
#
# Signs a pushed image keylessly with the identity of the Images workflow on main, attests its
# SBOM, and verifies both the way stubbi/cloud does before it pins a digest, more strictly: the
# certificate must name this repository's .github/workflows/images.yaml on refs/heads/main and the
# commit the image was built from. So the commit in the image's tag is the commit in its
# signature.
#
#   scripts/sign-image.sh ghcr.io/stubbi/qed-<name>@sha256:<digest> <commit>
#
# Runs only in the Images workflow, whose job grants id-token: write. Needs cosign and syft, and
# a login to ghcr.io in ~/.docker/config.json.

set -euo pipefail

IDENTITY=https://github.com/stubbi/qed/.github/workflows/images.yaml@refs/heads/main
ISSUER=https://token.actions.githubusercontent.com

[[ $# -eq 2 ]] || {
  echo "usage: scripts/sign-image.sh ghcr.io/stubbi/qed-<name>@sha256:<digest> <commit>" >&2
  exit 2
}
ref="$1"
commit="$2"
[[ "$ref" =~ ^ghcr\.io/stubbi/qed-[a-z]+@sha256:[0-9a-f]{64}$ ]] || {
  echo "FAIL: '$ref' is not ghcr.io/stubbi/qed-<name>@sha256:<digest>" >&2
  exit 2
}
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || {
  echo "FAIL: '$commit' is not a full commit" >&2
  exit 2
}

expected=(
  --certificate-identity "$IDENTITY"
  --certificate-oidc-issuer "$ISSUER"
  --certificate-github-workflow-repository stubbi/qed
  --certificate-github-workflow-ref refs/heads/main
  --certificate-github-workflow-sha "$commit"
)

cosign sign --yes "$ref"
cosign verify "${expected[@]}" "$ref" >/dev/null
echo "ok: signed $ref as $IDENTITY at $commit"

sbom="$(mktemp)"
trap 'rm -f "$sbom"' EXIT
syft scan "registry:$ref" --output "spdx-json=$sbom"
cosign attest --yes --type spdxjson --predicate "$sbom" "$ref"
cosign verify-attestation --type spdxjson "${expected[@]}" "$ref" >/dev/null
echo "ok: attested the SPDX SBOM of $ref"
