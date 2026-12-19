# syntax=ghcr.io/stubbi/qed-mirror/docker/dockerfile:1.29.0@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
ARG QED_VERIFY_IMAGE
ARG QED_SOURCE_LIBRARY
ARG QED_SOURCE_VERIFY
ARG QED_CANDIDATE_IMAGE=packed
FROM ${QED_SOURCE_LIBRARY} AS source
FROM ${QED_SOURCE_VERIFY} AS old-verifier
FROM ${QED_VERIFY_IMAGE} AS pack
# A pack-only stage must be able to link files without changing their owners.
# hadolint ignore=DL3002
USER 0
COPY --from=source /opt/env/v4.33.1-fc-9097e2f9 /opt/env/v4.33.1-fc-9097e2f9
COPY deploy/environment/repack.sh deploy/environments/merge-libraries.sh deploy/environments/v4.33.1-fc-9097e2f9/pins.tsv /recipe/
RUN --network=none --mount=from=source,source=/opt/env/v4.33.1-fc-9097e2f9,target=/source \
    /bin/bash /recipe/repack.sh pack /source /opt/env/v4.33.1-fc-9097e2f9 /source-toolchain /opt/lean/v4.33.1 /recipe/pins.tsv /recipe/merge-libraries.sh

FROM scratch AS packed
COPY --from=pack /opt/env/v4.33.1-fc-9097e2f9 /opt/env/v4.33.1-fc-9097e2f9

# Verify the pushed image, not the build directory. The caller signs only if
# this target succeeds. Its mounts are read-only and the step is offline.
FROM ${QED_CANDIDATE_IMAGE} AS candidate
FROM ${QED_VERIFY_IMAGE} AS qualify
COPY deploy/environment/repack.sh deploy/environments/merge-libraries.sh deploy/environments/v4.33.1-fc-9097e2f9/pins.tsv /recipe/
# The pinned compiler has files unreadable by uid 65534. Inspect every byte
# as root, with no network, read-only image mounts and no package execution.
# hadolint ignore=DL3002
USER 0
WORKDIR /tmp
RUN --network=none \
    --mount=from=source,source=/opt/env/v4.33.1-fc-9097e2f9,target=/source,readonly \
    --mount=from=old-verifier,source=/opt/lean/v4.33.1,target=/source-toolchain,readonly \
    --mount=from=candidate,source=/opt/env/v4.33.1-fc-9097e2f9,target=/opt/env/v4.33.1-fc-9097e2f9,readonly \
    /bin/bash /recipe/repack.sh verify /source /opt/env/v4.33.1-fc-9097e2f9 /source-toolchain /opt/lean/v4.33.1 /recipe/pins.tsv /recipe/merge-libraries.sh
# Only the unprivileged stage runs Lake or a package's code.
USER 65534:65534
RUN --network=none \
    --mount=from=source,source=/opt/env/v4.33.1-fc-9097e2f9,target=/source,readonly \
    --mount=from=old-verifier,source=/opt/lean/v4.33.1,target=/source-toolchain,readonly \
    --mount=from=candidate,source=/opt/env/v4.33.1-fc-9097e2f9,target=/opt/env/v4.33.1-fc-9097e2f9,readonly \
    /bin/bash /recipe/repack.sh qualify /source /opt/env/v4.33.1-fc-9097e2f9 /source-toolchain /opt/lean/v4.33.1 /recipe/pins.tsv /recipe/merge-libraries.sh
