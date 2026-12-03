# syntax=docker/dockerfile:1.7
# The verify image: what every step pod runs. Public, no secrets, runs as uid 65534.
# It holds the Lean toolchains, the kernels, qed-export and qed-modcheck per toolchain, and
# qed-verify.
# An environment with a library (Mathlib at a commit) is a further image built FROM this one
# (deploy/verify/README.md).
#
#   docker buildx build -f deploy/verify/Dockerfile --sbom=true --provenance=mode=max -t … .

ARG DEBIAN=public.ecr.aws/docker/library/debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
# The snapshot.debian.org time DEBIAN was built from, as its /etc/apt/sources.list.d/debian.sources
# names it. Packages come from that snapshot, so their pinned versions stay available; the build
# stops when the two disagree. Move both, and the package versions, in one commit.
ARG DEBIAN_SNAPSHOT=20261123T000000Z
ARG RUST=public.ecr.aws/docker/library/rust:1.90-bookworm@sha256:01f6ff4b54f6a08c5f70bed529526733858d8d601e6782f77bae936e26254cc4

FROM ${RUST} AS verify
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY migrations ./migrations
RUN cargo build --locked --release -p qed-verify

FROM ${DEBIAN} AS debian
ARG DEBIAN_SNAPSHOT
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
# lean4export at v4.33.0 for toolchains before v4.36; lean4lean at the last commit on v4.33.1.
ARG LEAN4EXPORT_COMMIT=15f6055e299ad5b89345e533cc2192f4cc00f659
ARG LEAN4LEAN_COMMIT=61ff34ddcc852e9cec61a73f3e688b6b2011b78e
RUN git clone --quiet https://github.com/leanprover/lean4export /src/lean4export; \
    git -C /src/lean4export checkout --quiet "${LEAN4EXPORT_COMMIT}"; \
    PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/build.sh leanprover/lean4:v4.33.1 /opt/qed-export/v4.33.1 /src/lean4export; \
    PATH="/opt/lean/v4.36.0/bin:$PATH" sh /src/deploy/lean/build.sh leanprover/lean4:v4.36.0 /opt/qed-export/v4.36.0; \
    rm -rf /src/lean4export
WORKDIR /opt/lean4lean/v4.33.1
RUN git clone --quiet https://github.com/digama0/lean4lean .; \
    git checkout --quiet "${LEAN4LEAN_COMMIT}"; \
    PATH="/opt/lean/v4.33.1/bin:$PATH" lake build lean4lean; \
    rm -rf .git

FROM debian
# git and CA certificates for the fetch step; nothing else.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates=20250419~deb12u2 git=1:2.39.5-0+deb12u3 \
 && rm -rf /var/lib/apt/lists/*
COPY --from=lean /opt/lean /opt/lean
COPY --from=lean /opt/qed-export/v4.33.1/bin/qed-export /opt/qed-export/v4.33.1/bin/qed-export
COPY --from=lean /opt/qed-export/v4.33.1/bin/qed-modcheck /opt/qed-export/v4.33.1/bin/qed-modcheck
COPY --from=lean /opt/qed-export/v4.36.0/bin/qed-export /opt/qed-export/v4.36.0/bin/qed-export
COPY --from=lean /opt/qed-export/v4.36.0/bin/qed-modcheck /opt/qed-export/v4.36.0/bin/qed-modcheck
COPY --from=lean /opt/lean4lean/v4.33.1/.lake/build/bin/lean4lean /opt/lean4lean/v4.33.1/bin/lean4lean
COPY --from=verify /src/target/release/qed-verify /usr/local/bin/qed-verify
ENV QED_VERIFY_BIN=/usr/local/bin/qed-verify
USER 65534:65534
WORKDIR /work
ENTRYPOINT ["/usr/local/bin/qed-verify"]
