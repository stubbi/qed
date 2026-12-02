# syntax=docker/dockerfile:1.7
# qed-worker, with qed-verify beside it (local runs and the measuring shim).
#
#   docker buildx build -f deploy/worker/Dockerfile --sbom=true --provenance=mode=max -t … .
#
# Base images are pinned by digest (the multi-platform index). Move a pin in its own commit.
FROM public.ecr.aws/docker/library/rust:1.90-bookworm@sha256:01f6ff4b54f6a08c5f70bed529526733858d8d601e6782f77bae936e26254cc4 AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY migrations ./migrations
RUN cargo build --locked --release -p qed-worker -p qed-verify

# glibc, libgcc and CA certificates; no shell, no package manager.
FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
COPY --from=build /src/target/release/qed-worker /usr/local/bin/qed-worker
COPY --from=build /src/target/release/qed-verify /usr/local/bin/qed-verify
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/qed-worker"]
CMD ["serve"]
