#!/usr/bin/env bash
# Disposable hosted runner only. No production credentials or endpoint.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted &&
   "${GITHUB_EVENT_NAME:-}" == pull_request && "${GITHUB_REPOSITORY:-}" == stubbi/qed ]] || {
  echo 'Run only in the QED GitHub-hosted pull request job.' >&2
  exit 2
}
report="${RUNNER_TEMP:?}/collector-wire"
mkdir -p "$report"
scripts/free-runner-disk.sh | tee "$report/disk.txt"
export TOOLS_DIR="$RUNNER_TEMP/collector-tools"
scripts/install-ci-tools.sh cosign
export PATH="$TOOLS_DIR/bin:$PATH"
bash scripts/bench/gvisor-imports/hosted-runtime.sh "$report/runtime"

# Compile the exact production collector source and lockfile in the same pinned
# Rust Bookworm builder as the verifier Dockerfile. Add only the test adapter in
# a fresh detached checkout; never alter the signed verifier image or its TLS.
commit=b199db1de42cc2a1632978bb97f33ccbff70f45d
builder=public.ecr.aws/docker/library/rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc
build="$(mktemp -d "$RUNNER_TEMP/collector-build.XXXXXX")"
source="$build/source"
cleanup() {
  if [[ -d "$source" ]]; then
    git worktree remove --force "$source"
  fi
  rm -rf -- "$build"
}
trap cleanup EXIT
git worktree add --detach "$source" "$commit"
[[ "$(git -C "$source" rev-parse HEAD)" == "$commit" ]]
mkdir -p "$source/crates/qed-verify/examples" "$build/cargo" "$build/target"
cp scripts/bench/collector-wire/collector_mock.rs "$source/crates/qed-verify/examples/collector_mock.rs"
git -C "$source" diff --exit-code
{
  printf 'collector source: %s\nRust builder: %s\n' "$commit" "$builder"
  sha256sum "$source/Cargo.lock" "$source/crates/qed-verify/src/collect.rs" \
    "$source/crates/qed-verify/src/transfer.rs" "$source/crates/qed-verify/src/wire.rs" \
    "$source/crates/qed-verify/examples/collector_mock.rs"
} > "$report/build-inputs.txt"
docker run --rm --platform linux/amd64 --user "$(id -u):$(id -g)" \
  -e HOME=/tmp -e RUSTUP_TOOLCHAIN=1.100.1 -e CARGO_HOME=/build/cargo -e CARGO_TARGET_DIR=/build/target \
  -e 'RUSTFLAGS=--remap-path-prefix=/src=/qed --remap-path-prefix=/build/cargo=/cargo' \
  -e CARGO_PROFILE_RELEASE_STRIP=debuginfo \
  -v "$source:/src:ro" -v "$build/cargo:/build/cargo:rw" -v "$build/target:/build/target:rw" \
  -v "$report:/evidence:rw" -w /src --entrypoint /bin/bash "$builder" -ec \
  'rustc --version; cargo tree --locked -p qed-verify -e features -i reqwest@0.12.28 > /evidence/reqwest-features.txt; cargo build --locked --release -p qed-verify --example collector_mock' \
  2>&1 | tee "$report/build.log"
binary="$build/target/release/examples/collector_mock"
sha256sum "$binary" >> "$report/build-inputs.txt"
# Keep the executable, but release compiler caches before pulling and extracting Lean.
cp "$binary" "$build/collector-mock"
rm -rf -- "$build/cargo" "$build/target"
python3 scripts/bench/collector-wire/measure.py --binary "$build/collector-mock" --out "$report/results"
