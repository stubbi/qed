#!/usr/bin/env bash
#
# Installs the tools CI uses, each at a pinned version and checked against its SHA-256, into
# $TOOLS_DIR (default $RUNNER_TEMP/tools), and adds its bin/ to $GITHUB_PATH when set.
#
#   scripts/install-ci-tools.sh <tool>...
#
# Tools: actionlint, bubblewrap, buildx, cargo-deny, cargo-nextest, cosign, hadolint, node, shellcheck, syft, and python: a virtual
# environment with the hash-pinned packages of scripts/ci/requirements.txt (PyYAML for the pipeline
# tests, zizmor). buildx also creates the builder `qed`, which runs the pinned BuildKit image, from
# its copy in ghcr.io/stubbi/qed-mirror (scripts/ci/mirrored-images.txt); log in to ghcr.io first.
# The SHA-256 of each archive is the one its release publishes, except shellcheck's,
# whose release publishes none; that one was taken from the download on 2 December 2026.
# cargo-nextest's is the digest GitHub lists for the release asset. Move a
# pin in a commit of its own that says what changed upstream.
#
# bubblewrap is the verifier image's (deploy/verify/Dockerfile): the same Debian package from the
# same snapshot, with the SHA-256 the snapshot's signed index gives it. The batch sandbox runs
# `bwrap` from /usr/bin, so it goes there with sudo, and AppArmor may be told to let it make user
# namespaces. That changes the machine, so it installs only on a GitHub Actions runner, which is
# thrown away after the job.

set -euo pipefail

ACTIONLINT=1.7.12
ACTIONLINT_SHA256=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
BUILDX=0.39.1
BUILDX_SHA256=903090816da68f8bc1a2ff5346dd163a5adacfce4548d003c75df42cd47a9bf4
BUILDKIT_IMAGE=ghcr.io/stubbi/qed-mirror/moby/buildkit:v0.35.1@sha256:baf6138eb8c37644800c7c913fba051e840ebb9ba13eaf92d92ef9a1712d0b4c
CARGO_DENY=0.22.2
CARGO_DENY_SHA256=9f831cfb5d03a5093c0810091a7bd3b5e4724a1288cbe5718d8ce8cef2590adf
CARGO_NEXTEST=0.9.154
CARGO_NEXTEST_SHA256=4168dffaa1d41dd9490c7027e4f59fe654d0a139cebcc96bf418d42c7c4b0e31
COSIGN=3.1.5
COSIGN_SHA256=912502def4baf810eaf36b210a4f51e1da214f9f6d664e2a9a2154cfc67ee0d6
HADOLINT=2.14.0
HADOLINT_SHA256=6bf226944684f56c84dd014e8b979d27425c0148f61b3bd99bcc6f39e9dc5a47
# Node.js for deploy/lean-browser/bench.mjs; the SHA-256 is the one SHASUMS256.txt of the release gives
NODE=24.24.0
NODE_SHA256=e18f625c59096773a08eabc889e41a9b44a265478ca3ad36441b66f8216dde17
SHELLCHECK=0.11.0
SHELLCHECK_SHA256=8c3be12b05d5c177a04c29e3c78ce89ac86f1595681cab149b65b97c4e227198
SYFT=1.57.2
SYFT_SHA256=ad92bd3ec1b94a3df01d4d0aec199afa9c42b72e86da436ff5f837914d32706b
BUBBLEWRAP_VERSION=0.8.0-2+deb12u1
BUBBLEWRAP_SHA256=3cc9134a3286ad01a323dcd924ba123eb634cefaeec82d774257e06308aeaadb
DEBIAN_SNAPSHOT=20261123T000000Z

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
tools="${TOOLS_DIR:-${RUNNER_TEMP:?set TOOLS_DIR or RUNNER_TEMP}/tools}"
mkdir -p "$tools/bin"
# Absolute, so the links to the virtual environment resolve when TOOLS_DIR is relative.
tools="$(cd "$tools" && pwd)"
bin="$tools/bin"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fetch() {
  curl -fsSL --retry 3 -o "$work/$1" "$2"
  echo "$3  $work/$1" | sha256sum --check --quiet - || {
    echo "FAIL: $2 does not have the pinned SHA-256 $3" >&2
    exit 1
  }
}

for tool in "$@"; do
  case "$tool" in
  actionlint)
    fetch actionlint.tar.gz \
      "https://github.com/rhysd/actionlint/releases/download/v$ACTIONLINT/actionlint_${ACTIONLINT}_linux_amd64.tar.gz" \
      "$ACTIONLINT_SHA256"
    tar -xzf "$work/actionlint.tar.gz" -C "$bin" actionlint
    ;;
  browser-stage0)
    # Native stage0 links 32-bit libraries before Emscripten builds the browser bundle.
    [[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_OS:-}" == Linux ]] || exit 1
    sudo dpkg --add-architecture i386
    sudo apt-get update
    sudo apt-get install -y --no-install-recommends \
      gcc-multilib=4:13.2.0-7ubuntu1 g++-multilib=4:13.2.0-7ubuntu1 \
      ccache=4.9.1-1 libuv1-dev:i386=1.48.0-1.1build1 \
      libssl-dev:i386=3.0.13-0ubuntu3.18 pkgconf:i386=1.8.1-2build1 brotli=1.1.0-2ubuntu0.1
    ;;
  buildx)
    fetch docker-buildx "https://github.com/docker/buildx/releases/download/v$BUILDX/buildx-v$BUILDX.linux-amd64" \
      "$BUILDX_SHA256"
    # The Docker CLI looks for plugins in ~/.docker/cli-plugins before the system's directories.
    install -D -m 0755 "$work/docker-buildx" "${DOCKER_CONFIG:-$HOME/.docker}/cli-plugins/docker-buildx"
    docker buildx create --name qed --driver docker-container --driver-opt "image=$BUILDKIT_IMAGE" \
      --use --bootstrap >/dev/null
    ;;
  cargo-deny)
    fetch cargo-deny.tar.gz \
      "https://github.com/EmbarkStudios/cargo-deny/releases/download/$CARGO_DENY/cargo-deny-$CARGO_DENY-x86_64-unknown-linux-musl.tar.gz" \
      "$CARGO_DENY_SHA256"
    tar -xzf "$work/cargo-deny.tar.gz" -C "$bin" --strip-components=1 \
      "cargo-deny-$CARGO_DENY-x86_64-unknown-linux-musl/cargo-deny"
    ;;
  cargo-nextest)
    fetch cargo-nextest.tar.gz \
      "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$CARGO_NEXTEST/cargo-nextest-$CARGO_NEXTEST-x86_64-unknown-linux-gnu.tar.gz" \
      "$CARGO_NEXTEST_SHA256"
    tar -xzf "$work/cargo-nextest.tar.gz" -C "$bin" cargo-nextest
    ;;
  cosign)
    fetch cosign "https://github.com/sigstore/cosign/releases/download/v$COSIGN/cosign-linux-amd64" "$COSIGN_SHA256"
    install -m 0755 "$work/cosign" "$bin/cosign"
    ;;
  hadolint)
    fetch hadolint "https://github.com/hadolint/hadolint/releases/download/v$HADOLINT/hadolint-linux-x86_64" \
      "$HADOLINT_SHA256"
    install -m 0755 "$work/hadolint" "$bin/hadolint"
    ;;
  node)
    fetch node.tar.xz "https://nodejs.org/dist/v$NODE/node-v$NODE-linux-x64.tar.xz" "$NODE_SHA256"
    mkdir -p "$tools/node"
    tar -xJf "$work/node.tar.xz" -C "$tools/node" --strip-components=1
    ln -sf "$tools/node/bin/node" "$bin/node"
    ;;
  shellcheck)
    fetch shellcheck.tar.xz \
      "https://github.com/koalaman/shellcheck/releases/download/v$SHELLCHECK/shellcheck-v$SHELLCHECK.linux.x86_64.tar.xz" \
      "$SHELLCHECK_SHA256"
    tar -xJf "$work/shellcheck.tar.xz" -C "$bin" --strip-components=1 "shellcheck-v$SHELLCHECK/shellcheck"
    ;;
  syft)
    fetch syft.tar.gz "https://github.com/anchore/syft/releases/download/v$SYFT/syft_${SYFT}_linux_amd64.tar.gz" \
      "$SYFT_SHA256"
    tar -xzf "$work/syft.tar.gz" -C "$bin" syft
    ;;
  bubblewrap)
    [[ "${GITHUB_ACTIONS:-}" == true ]] || {
      echo "FAIL: bubblewrap installs into the system and changes AppArmor; it installs only on a GitHub Actions runner" >&2
      exit 1
    }
    fetch bubblewrap.deb \
      "https://snapshot.debian.org/archive/debian/$DEBIAN_SNAPSHOT/pool/main/b/bubblewrap/bubblewrap_${BUBBLEWRAP_VERSION}_amd64.deb" \
      "$BUBBLEWRAP_SHA256"
    sudo dpkg -i "$work/bubblewrap.deb" >/dev/null
    # Ubuntu 24.04 gives a user namespace no privilege inside unless AppArmor allows its program.
    # Allow this one program, as Ubuntu's own profiles do for others.
    if [[ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null || true)" == 1 ]]; then
      printf '%s\n' 'abi <abi/4.0>,' 'include <tunables/global>' \
        'profile bwrap /usr/bin/bwrap flags=(unconfined) {' '  userns,' '}' |
        sudo tee /etc/apparmor.d/bwrap >/dev/null
      sudo apparmor_parser --replace /etc/apparmor.d/bwrap
    fi
    [[ "$(/usr/bin/bwrap --version)" == "bubblewrap ${BUBBLEWRAP_VERSION%%-*}" ]] || {
      echo "FAIL: /usr/bin/bwrap is not bubblewrap ${BUBBLEWRAP_VERSION%%-*}" >&2
      exit 1
    }
    ;;
  python)
    python3 -m venv "$tools/venv"
    "$tools/venv/bin/pip" install --quiet --disable-pip-version-check --require-hashes --only-binary :all: \
      -r "$root/scripts/ci/requirements.txt"
    ln -sf "$tools/venv/bin/python" "$bin/python-ci"
    ln -sf "$tools/venv/bin/zizmor" "$bin/zizmor"
    ;;
  *)
    echo "FAIL: unknown tool '$tool'" >&2
    exit 2
    ;;
  esac
  echo "installed $tool"
done

[[ -z "${GITHUB_PATH:-}" ]] || echo "$bin" >>"$GITHUB_PATH"
