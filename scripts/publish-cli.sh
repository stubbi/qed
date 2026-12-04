#!/usr/bin/env bash
# Publish the archives produced by the CLI release job.
set -euo pipefail

version=$1
commit=$2
tag="cli-v$version"

# Derive the manifest from exactly the supported archive names and Cargo version.
python3 scripts/package-cli.py manifest packages "$commit" --version="$version"

repo=${GITHUB_REPOSITORY:?}
if [[ "$repo" != stubbi/qed || "${GITHUB_REF:-}" != refs/heads/main || "$commit" != "${GITHUB_SHA:-}" ]]; then
  echo "Publish from the exact commit checked on stubbi/qed main." >&2
  exit 1
fi

refs=$(gh api "repos/$repo/git/matching-refs/tags/$tag" --jq ".[] | select(.ref == \"refs/tags/$tag\") | .ref")
releases=$(gh api --paginate "repos/$repo/releases?per_page=100" --jq ".[] | select(.tag_name == \"$tag\") | .tag_name")
if [[ -n "$refs" || -n "$releases" ]]; then
  echo "$tag already has a tag or release. Check its state before attempting publication." >&2
  exit 1
fi

(
  cd packages
  sha256sum --strict --check SHA256SUMS
  cosign sign-blob --yes --bundle SHA256SUMS.sigstore.json SHA256SUMS
  cosign verify-blob --bundle SHA256SUMS.sigstore.json \
    --certificate-identity https://github.com/stubbi/qed/.github/workflows/cli-release.yaml@refs/heads/main \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com SHA256SUMS
  gh release create "$tag" ./* --repo "$repo" --target "$commit" --draft \
    --title "QED CLI $version" \
    --notes "Install and verify these archives at https://qed.so/cli. Built from $commit."
)
gh release edit "$tag" --repo "$repo" --draft=false
