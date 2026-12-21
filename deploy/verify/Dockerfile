# syntax=ghcr.io/stubbi/qed-mirror/docker/dockerfile:1.29.0@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
#
# qed-verify: what every step pod runs (docs/verification.md, "Kubernetes"). It holds the Lean
# toolchains, the kernels, qed-export and qed-modcheck per toolchain, and qed-verify. Build this
# private image from the repository root with scripts/build-image.sh:
#
#   scripts/build-image.sh verify <full commit> main-<UTC yyyymmddhhmmss>-<7-char commit> load
#
# qed-verify reports QED_COMMIT and QED_TAG (`qed-verify --version`); the build stops without them.
# Unlike qed-web and qed-worker, the image runs on Debian with a shell and git, as uid 65534: the
# steps run `/bin/sh` and `git`, and step pods run as 65534
# (docs/decisions/0007-verify-image-runtime.md). The Images workflow publishes it only when one of
# its own inputs changed (VERIFY_PATHS in .github/workflows/images.yaml). Base images are pinned by
# the digest of their multi-platform index and pulled from their byte-for-byte copies in
# ghcr.io/stubbi/qed-mirror; move a pin in a commit of its own, here and in
# scripts/ci/mirrored-images.txt.

# Bookworm, as the runtime below, so the binary needs no newer glibc than the image has.
FROM ghcr.io/stubbi/qed-mirror/rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc AS verify
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY migrations ./migrations
ARG QED_COMMIT
ARG QED_TAG
# Paths in panic messages do not depend on where the build ran.
ENV RUSTFLAGS="--remap-path-prefix=/src=/qed --remap-path-prefix=/usr/local/cargo=/cargo" \
    CARGO_PROFILE_RELEASE_STRIP=debuginfo
RUN [[ "${QED_COMMIT}" =~ ^[0-9a-f]{40}$ ]] || { echo "set QED_COMMIT to the full commit" >&2; exit 1; }; \
    [[ "${QED_TAG}" =~ ^main-[0-9]{14}-([0-9a-f]{7})$ && "${QED_COMMIT}" == "${BASH_REMATCH[1]}"* ]] \
      || { echo "QED_TAG must be main-<UTC yyyymmddhhmmss>-<first 7 characters of QED_COMMIT>" >&2; exit 1; }; \
    cargo build --locked --release -p qed-verify; \
    install -D -m 0555 target/release/qed-verify /out/qed-verify

FROM ghcr.io/stubbi/qed-mirror/debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS debian
# The snapshot.debian.org time the Debian base was built from, as its
# /etc/apt/sources.list.d/debian.sources names it. Packages come from that snapshot, so their
# pinned versions stay available; the build stops when the two disagree. Move the base, the
# snapshot and the package versions in one commit.
ARG DEBIAN_SNAPSHOT=20261123T000000Z
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
RUN sources=/etc/apt/sources.list.d/debian.sources; \
    grep -qx "# http://snapshot.debian.org/archive/debian/${DEBIAN_SNAPSHOT}" "$sources" \
      || { echo "DEBIAN_SNAPSHOT is not the snapshot of the base image" >&2; exit 1; }; \
    sed -i -e "s|^URIs: http://deb.debian.org/\(debian\(-security\)\?\)\$|URIs: http://snapshot.debian.org/archive/\1/${DEBIAN_SNAPSHOT}\nCheck-Valid-Until: no|" "$sources"; \
    [[ "$(grep -c "^URIs: http://snapshot.debian.org/archive/" "$sources")" == 2 ]] \
      || { echo "apt does not read the snapshot" >&2; exit 1; }

FROM debian AS lean
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates=20250419~deb12u2 curl=7.88.1-10+deb12u15 git=1:2.39.5-0+deb12u3 \
      zstd=1.5.4+dfsg2-5 \
 && rm -rf /var/lib/apt/lists/*
# Release tarballs, checked against the SHA-256 measured when the pin moved.
ARG LEAN_4_33_1_SHA256=890afd185370f85666025b883914ab4f4b339136f8c96167b69cfb62aecaf235
ARG LEAN_4_36_0_SHA256=2b7ab1ed8b92d2e6abfaf41344823b510064dbc9c0260cac73eb496ab2dea6eb
RUN for v in "4.33.1:${LEAN_4_33_1_SHA256}" "4.36.0:${LEAN_4_36_0_SHA256}"; do \
      ver="${v%%:*}"; sum="${v##*:}"; \
      curl -fsSL -o /tmp/lean.tar.zst "https://github.com/leanprover/lean4/releases/download/v${ver}/lean-${ver}-linux.tar.zst"; \
      echo "${sum}  /tmp/lean.tar.zst" | sha256sum -c -; \
      mkdir -p "/opt/lean/v${ver}"; tar --zstd -xf /tmp/lean.tar.zst -C "/opt/lean/v${ver}" --strip-components=1; \
      rm /tmp/lean.tar.zst; \
    done
COPY deploy/lean /src/deploy/lean
# lean4export at v4.33.0 for toolchains before v4.36; lean4lean at the last commit for v4.33, with
# its fixes to inductive types (ba5cc53) and to the size of Nat numerals (8a3735a, stubbi/qed#298).
ARG LEAN4EXPORT_COMMIT=15f6055e299ad5b89345e533cc2192f4cc00f659
ARG LEAN4LEAN_COMMIT=8a3735aa0b6674445a04ec48a75fdbdd3343020a
RUN git clone --quiet https://github.com/leanprover/lean4export /src/lean4export; \
    git -C /src/lean4export checkout --quiet "${LEAN4EXPORT_COMMIT}"; \
    PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/build.sh leanprover/lean4:v4.33.1 /opt/qed-export/v4.33.1 /src/lean4export; \
    PATH="/opt/lean/v4.36.0/bin:$PATH" sh /src/deploy/lean/build.sh leanprover/lean4:v4.36.0 /opt/qed-export/v4.36.0; \
    rm -rf /src/lean4export
# The held private import observer is built only for the exact v4.33.1 pin.
# It is not a kernel, and no environment descriptor selects it.
RUN PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/build-view-report.sh /opt/qed-view-report/v4.33.1; \
    sha256sum /opt/qed-view-report/v4.33.1/bin/qed-view-report
# The library indexer of ADR 0057, Work 2 (docs/library-index.md), for the exact v4.33.1 pin. It is
# not a kernel: it writes search data, which no verdict reads.
RUN PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/build-index.sh /opt/qed-index/v4.33.1
# qed-lean4lean is lean4lean's Main.lean with QED's module lookup, one import for several modules
# and the rule for a name a module's imports have (deploy/lean/replay). Its replay is a copy of
# replayFromImports from Lean4Lean/Replay.lean, so the build first checks that this file is the one
# the copy was made from. The build stops unless qed-lean4lean replays the modules lean4lean does
# and gives every run the verdict lean4lean gives with a process per module, except where that rule
# departs from it (docs/decisions/0022-module-lookup-without-a-scan.md,
# 0026-kernel-replay-imports-once.md, deploy/lean/replay/same-verdicts.sh).
WORKDIR /opt/lean4lean/v4.33.1
RUN git clone --quiet https://github.com/digama0/lean4lean .; \
    git checkout --quiet "${LEAN4LEAN_COMMIT}"; \
    sha256sum -c /src/deploy/lean/replay/lean4lean-replay.sha256; \
    cp /src/deploy/lean/replay/QedModules.lean QedModules.lean; \
    cp Main.lean QedLean4lean.lean; \
    git apply -p0 /src/deploy/lean/replay/lean4lean.patch; \
    printf '\n[[lean_lib]]\nname = "QedModules"\n\n[[lean_exe]]\nname = "qed-lean4lean"\nroot = "QedLean4lean"\nsupportInterpreter = true\n' >> lakefile.toml; \
    PATH="/opt/lean/v4.33.1/bin:$PATH" lake build lean4lean qed-lean4lean; \
    install -D -m 0755 .lake/build/bin/lean4lean bin/lean4lean; \
    install -D -m 0755 .lake/build/bin/qed-lean4lean bin/qed-lean4lean; \
    PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/replay/same-modules.sh bin/lean4lean bin/qed-lean4lean; \
    PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/replay/same-verdicts.sh bin/lean4lean bin/qed-lean4lean; \
    PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/build-lean4lean-view-report.sh /opt/lean4lean/v4.33.1; \
    sha256sum bin/*; \
    rm -rf .git

# The export inputs of the counted kernels (ADR 0056, decision 5), for checks of submitted exports.
# qed-leanchecker-export is Lean's kernel behind a reader of the canonical form; qed-lean4lean-export
# is lean4lean's kernel behind a reader of its own, which shares no code with the first (rule 2),
# built in the lean4lean checkout above after qed-lean4lean, so qed-lean4lean does not change. Each
# is a binary of its own, so the keyed binaries (deploy/verify/keyed-binaries.sha256) do not change.
# The build stops unless each gives every case of deploy/lean/export-input/export-verdicts.sh its
# verdict, the second the one the first gives, and unless the two readers agree on every mutant of
# deploy/lean/export-input/differential.sh. Nothing runs them until QED_EXPORT_CHECKS names an
# environment.
RUN PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/export-input/build.sh leanchecker /opt/qed-export-input/v4.33.1 && \
    PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/export-input/build.sh lean4lean /opt/lean4lean/v4.33.1 /opt/qed-export-input/v4.33.1

# The core environments (the toolchains alone) and each toolchain's reference table: the local hash
# of every public constant of its Init, from an export that only the toolchain and qed-export
# produce. The worker reads them, with the toolchains, from this image's /opt
# (docs/decisions/0008-environment-images.md). Measure the pinned installed import parts once
# during the image build rather than hashing the entire toolchain for every proof.
FROM lean AS environments
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
COPY --from=verify /out/qed-verify /usr/local/bin/qed-verify
COPY deploy/verify/environments /opt/qed/environments
# The worker mounts /opt from this image. Its local copy of qed-verify can differ (ADR 0007).
RUN sha256sum /usr/local/bin/qed-verify > /opt/qed/environments/qed-verify.sha256
RUN for env in /opt/qed/environments/env-v*-core.json; do \
      version="${env##*/env-v}"; version="${version%%-*}"; \
      qed-verify reference --sandbox none --env "$env" --out "/opt/qed/environments/reference-v${version}.json"; \
    done; \
    qed-verify toolchain-manifest --root /opt/lean/v4.33.1 \
      --release leanprover/lean4:v4.33.1 --distribution-sha256 "${LEAN_4_33_1_SHA256}" \
      --os linux --architecture amd64 --out /opt/qed/environments/toolchain-v4.33.1.json

# Recreate the FC name table from the pinned library on the build host. Only
# the table reaches /opt/qed. The library stays a read-only input mount.
FROM ghcr.io/stubbi/qed-env@sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef AS fc_library
FROM environments AS fc_table
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
WORKDIR /tmp
RUN --network=none --mount=type=bind,from=fc_library,source=/opt/env/v4.33.1-fc-9097e2f9/lib/lean,target=/input/lean <<'TABLE'
set -euo pipefail
export LC_ALL=C HOME=/tmp LEAN_PATH=/input/lean LEAN_SYSROOT=/opt/lean/v4.33.1 LEAN_ABORT_ON_PANIC=1
export PATH=/opt/qed-export/v4.33.1/bin:/opt/lean/v4.33.1/bin:/usr/local/bin:/usr/bin:/bin
# Same public module order and quoting as scripts/qualification/name-table/build.py.
find /input/lean -type f -name '*.olean' -printf '%P\n' | awk -F/ '
{
  sub(/[.]olean$/, "", $NF)
  for(i=1;i<=NF;i++){
    if ($i !~ /^[A-Za-z0-9_\047.-]+$/) exit 1
    printf "%s", (i==1 ? "" : ".")
    printf "%s", ($i ~ /^[A-Za-z_][A-Za-z0-9_\047]*$/ ? $i : "«" $i "»")
  }
  print ""
}' | sort -u > /tmp/roots
mapfile -t roots < /tmp/roots
test "${#roots[@]}" = 10877
image=ghcr.io/stubbi/qed-env@sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef
env_id=v4.33.1-fc-9097e2f9
mkdir -p /opt/qed/name-tables
qed-export --library Init Std Lean Lake "${roots[@]}" |
  qed-verify name-table --environment "$env_id" --image "$image" --out table
echo 'f9f1ddd2fb148c85488fd707b68a21b0a413949e97f6e988e08ea546847703fc  table' | sha256sum --check
install -m 0444 table "/opt/qed/name-tables/$env_id.bin"
TABLE

FROM debian
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# git and CA certificates for the fetch steps; Debian's /bin/sh runs the steps' scripts. bubblewrap
# runs each member of a batch pod in a sandbox of its own (docs/decisions/0046-multi-pair-runs.md):
# the snapshot's package, checked against the SHA-256 measured when the pin moved, the same file CI
# runs the batch sandbox tests with (scripts/install-ci-tools.sh). It is installed in this stage
# only, so the stages that build the kernels and qed-modcheck do not change with it.
ARG BUBBLEWRAP_VERSION=0.8.0-2+deb12u1
ARG BUBBLEWRAP_SHA256=3cc9134a3286ad01a323dcd924ba123eb634cefaeec82d774257e06308aeaadb
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates=20250419~deb12u2 git=1:2.39.5-0+deb12u3 \
 && apt-get download "bubblewrap=${BUBBLEWRAP_VERSION}" \
 && echo "${BUBBLEWRAP_SHA256}  bubblewrap_${BUBBLEWRAP_VERSION}_amd64.deb" | sha256sum -c - \
 && dpkg -i "bubblewrap_${BUBBLEWRAP_VERSION}_amd64.deb" \
 && rm "bubblewrap_${BUBBLEWRAP_VERSION}_amd64.deb" \
 && [[ "$(bwrap --version)" == "bubblewrap ${BUBBLEWRAP_VERSION%%-*}" && ! -u /usr/bin/bwrap ]] \
 && rm -rf /var/lib/apt/lists/*
# Separate toolchain layers: a new version must not make nodes pull the other one again.
COPY --from=lean /opt/lean/v4.33.1 /opt/lean/v4.33.1
COPY --from=lean /opt/lean/v4.36.0 /opt/lean/v4.36.0
COPY --from=lean /opt/qed-export/v4.33.1/bin/qed-export /opt/qed-export/v4.33.1/bin/qed-export
COPY --from=lean /opt/qed-export/v4.33.1/bin/qed-modcheck /opt/qed-export/v4.33.1/bin/qed-modcheck
COPY --from=lean /opt/qed-export/v4.33.1/bin/qed-leanchecker /opt/qed-export/v4.33.1/bin/qed-leanchecker
COPY --from=lean /opt/qed-export-input/v4.33.1/bin/qed-leanchecker-export /opt/qed-export/v4.33.1/bin/qed-leanchecker-export
COPY --from=lean /opt/qed-view-report/v4.33.1/bin/qed-view-report /opt/qed-export/v4.33.1/bin/qed-view-report
COPY --from=lean /opt/qed-index/v4.33.1/bin/qed-index /opt/qed-export/v4.33.1/bin/qed-index
COPY --from=lean /opt/qed-export/v4.36.0/bin/qed-export /opt/qed-export/v4.36.0/bin/qed-export
COPY --from=lean /opt/qed-export/v4.36.0/bin/qed-modcheck /opt/qed-export/v4.36.0/bin/qed-modcheck
COPY --from=lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean
COPY --from=lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean-export /opt/lean4lean/v4.33.1/bin/qed-lean4lean-export
COPY --from=lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean-view-report /opt/lean4lean/v4.33.1/bin/qed-lean4lean-view-report
COPY --from=environments /opt/qed/environments /opt/qed/environments
COPY --from=fc_table /opt/qed/name-tables /opt/qed/name-tables
COPY --from=verify /out/qed-verify /usr/local/bin/qed-verify
ENV QED_VERIFY_BIN=/usr/local/bin/qed-verify
USER 65534:65534
WORKDIR /work
ENTRYPOINT ["/usr/local/bin/qed-verify"]
