# syntax=docker/dockerfile:1.29.0@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# The signed verifier supplies the exact Lean toolchain. The final image carries
# only the built library; the worker and the fresh step pods mount its digest.
ARG QED_VERIFY_IMAGE
FROM ${QED_VERIFY_IMAGE} AS library
USER 0
ARG ENVIRONMENT_ID
COPY deploy/environments/${ENVIRONMENT_ID}/ /recipe/
RUN install -d -o 65534 -g 65534 "/opt/env/${ENVIRONMENT_ID}"
USER 65534:65534
WORKDIR /opt/env/${ENVIRONMENT_ID}
RUN /bin/sh /recipe/fetch.sh
RUN --network=none /bin/sh /recipe/build.sh

FROM scratch
ARG ENVIRONMENT_ID
COPY --from=library /opt/env/${ENVIRONMENT_ID} /opt/env/${ENVIRONMENT_ID}
