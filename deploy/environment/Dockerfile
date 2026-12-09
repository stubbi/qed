# syntax=docker/dockerfile:1.29.0@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# The signed verifier supplies the exact Lean toolchain. The final image carries
# only the built library; the worker and the fresh step pods mount its digest.
ARG QED_VERIFY_IMAGE
FROM ${QED_VERIFY_IMAGE} AS library
USER 0
# Node is a build-only tool for the pinned ProofWidgets source. Official
# linux-x64 archive, checked before unpacking; not in the final library image.
ADD --checksum=sha256:c54118104acc524633b5abe106bbf44a53126ec8b4e5fa105cb92b5d7de8a1a1 https://nodejs.org/dist/v22.23.5/node-v22.23.5-linux-x64.tar.gz /tmp/qed-node.tar.gz
RUN mkdir -p /opt/qed-build-node \
 && tar -xzf /tmp/qed-node.tar.gz -C /opt/qed-build-node --strip-components=1 \
 && rm /tmp/qed-node.tar.gz
ENV PATH=/opt/qed-build-node/bin:$PATH
# curl for `lake exe cache get` in recipes that take Mathlib's published build
# cache (ADR 0020). Build stage only: not in the final library image.
RUN apt-get update \
 && apt-get install -y --no-install-recommends curl \
 && rm -rf /var/lib/apt/lists/*
ARG ENVIRONMENT_ID
COPY deploy/environments/${ENVIRONMENT_ID}/ /recipe/
COPY deploy/environments/merge-libraries.sh /recipe/merge-libraries.sh
RUN install -d -o 65534 -g 65534 "/opt/env/${ENVIRONMENT_ID}"
USER 65534:65534
WORKDIR /opt/env/${ENVIRONMENT_ID}
RUN /bin/sh /recipe/fetch.sh
RUN --network=none /bin/sh /recipe/build.sh

FROM scratch
ARG ENVIRONMENT_ID
COPY --from=library /opt/env/${ENVIRONMENT_ID} /opt/env/${ENVIRONMENT_ID}
