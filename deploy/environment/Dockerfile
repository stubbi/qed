# syntax=docker/dockerfile:1.29.0@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# The image holds only the built library: the directory the jobs of one Library images run built
# and checked at /opt/env/<id> (ADR 0020), passed as the build context `library`. The worker and
# the step pods mount its digest; the signed verifier supplies the toolchain.
FROM scratch
ARG ENVIRONMENT_ID
# The files keep their modes and modification times; the build ran as 65534, which owns them.
# `library` is a named build context, a directory, so it has no FROM of its own.
# hadolint ignore=DL3022
COPY --from=library --chown=65534:65534 . /opt/env/${ENVIRONMENT_ID}/
