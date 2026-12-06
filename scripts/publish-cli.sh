#!/usr/bin/env bash
# Publish the archives produced by the CLI release job.
set -euo pipefail

version=$1
commit=$2
tag="cli-v$version"

repo=${GITHUB_REPOSITORY:?}
if [[ "$repo" != stubbi/qed || "${GITHUB_REF:-}" != refs/heads/main || "$commit" != "${GITHUB_SHA:-}" ]]; then
  echo "Publish from the exact commit checked on stubbi/qed main." >&2
  exit 1
fi
if [[ "${QED_CLI_IMMUTABLE_RELEASES:-}" != enabled ]]; then
  echo "Enable immutable releases and set QED_CLI_IMMUTABLE_RELEASES=enabled as documented." >&2
  exit 1
fi

# Derive the manifest from exactly the supported archive names and Cargo version.
python3 scripts/package-cli.py manifest packages "$commit" --version="$version"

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
)

assert_tag_commit() {
  actual=$(gh api "repos/$repo/git/ref/tags/$tag" --jq .object.sha)
  if [[ "$actual" != "$commit" ]]; then
    echo "$tag points to $actual. Expected the approved commit $commit." >&2
    exit 1
  fi
}

# POST creates the ref only if it is unoccupied, including after a concurrent tag creation.
gh api --method POST "repos/$repo/git/refs" -f "ref=refs/tags/$tag" -f "sha=$commit" --jq .object.sha
assert_tag_commit
gh release create "$tag" packages/* --repo "$repo" --verify-tag --draft \
  --title "QED CLI $version" \
  --notes "Install and verify these archives at https://qedsquare.com/connect#cli. Built from $commit."
assert_tag_commit
gh release edit "$tag" --repo "$repo" --draft=false
assert_tag_commit
if [[ "$(gh api "repos/$repo/releases/tags/$tag" --jq '.immutable == true and .draft == false')" != true ]]; then
  echo "$tag is missing its immutable published state. Keep this release out of the download page." >&2
  exit 1
fi
