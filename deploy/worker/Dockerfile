# syntax=ghcr.io/stubbi/qed-mirror/docker/dockerfile:1.29.0@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
#
# qed-worker, with qed-verify beside it for local runs and the measuring shim. Built from the
# repository root by scripts/build-image.sh:
#
#   scripts/build-image.sh worker <full commit> main-<UTC yyyymmddhhmmss>-<7-char commit> load
#
# Both binaries report QED_COMMIT and QED_TAG (`--version`); the build stops without them. The
# image holds the binaries, glibc, libgcc and CA certificates: no shell and no package manager. It
# runs as uid 65532 and needs no writable path besides /tmp, so the root filesystem can be
# read-only. Base images are pinned by the digest of their multi-platform index and pulled from
# their byte-for-byte copies in ghcr.io/stubbi/qed-mirror; move a pin in a commit of its own, here
# and in scripts/ci/mirrored-images.txt.

FROM ghcr.io/stubbi/qed-mirror/rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS chef
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Cargo verifies registry checksums; the version and its dependency lock are fixed.
RUN cargo install --locked --version 0.1.78 cargo-chef
WORKDIR /src
# These flags must match the dependency cook and the final application build.
ENV RUSTFLAGS="--remap-path-prefix=/src=/qed --remap-path-prefix=/usr/local/cargo=/cargo" \
    CARGO_PROFILE_RELEASE_STRIP=debuginfo

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
COPY --from=planner /src/recipe.json recipe.json
RUN cargo chef cook --locked --release --bin qed-worker --bin qed-verify --recipe-path recipe.json
COPY . .
ARG QED_COMMIT
ARG QED_TAG
RUN [[ "${QED_COMMIT}" =~ ^[0-9a-f]{40}$ ]] || { echo "set QED_COMMIT to the full commit" >&2; exit 1; }; \
    [[ "${QED_TAG}" =~ ^main-[0-9]{14}-([0-9a-f]{7})$ && "${QED_COMMIT}" == "${BASH_REMATCH[1]}"* ]] \
      || { echo "QED_TAG must be main-<UTC yyyymmddhhmmss>-<first 7 characters of QED_COMMIT>" >&2; exit 1; }; \
    cargo build --locked --release --bin qed-worker --bin qed-verify; \
    install -D -m 0555 target/release/qed-worker /out/qed-worker; \
    install -D -m 0555 target/release/qed-verify /out/qed-verify

FROM ghcr.io/stubbi/qed-mirror/distroless/cc-debian13:nonroot@sha256:29ee70762214fe8190cea04ef1c0a84a8365879e047ce8f911ae5a5ab2355fa2
COPY --from=build /out/qed-worker /usr/local/bin/qed-worker
COPY --from=build /out/qed-verify /usr/local/bin/qed-verify
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/qed-worker"]
CMD ["serve"]
