# Images

| Image | Dockerfile | Runs | Base and user |
| --- | --- | --- | --- |
| `qed-web` | `deploy/web/Dockerfile` | the site Deployment | distroless `cc-debian13:nonroot`, uid 65532, no shell |
| `qed-worker` | `deploy/worker/Dockerfile` | the worker Deployment | distroless `cc-debian13:nonroot`, uid 65532, no shell |
| `qed-verify` | `deploy/verify/Dockerfile` | every step pod | Debian bookworm-slim with `/bin/sh`, `git` and CA certificates, uid 65534 ([ADR 0007](../docs/decisions/0007-verify-image-runtime.md)) |

`scripts/build-image.sh` builds each image, `scripts/smoke-image.sh` checks it, and
`scripts/sign-image.sh` signs it and attests its SBOM; docs/deployment.md has the whole release.

Every base image is pinned by the digest of its multi-platform index. The Lean release tarballs are
checked against their SHA-256; lean4export and lean4lean are cloned at pinned commits. Debian
packages are pinned by version, and apt reads them from the snapshot.debian.org time the Debian base
was built from (`DEBIAN_SNAPSHOT`), so a pinned version stays available after Debian replaces it.
The build stops when `DEBIAN_SNAPSHOT` is not the one the base image names; move the digest, the
snapshot and the versions together.

All three packages are private. Step pods pull `qed-verify` with the Secret that the worker's
`QED_VERIFY_PULL_SECRET` names, and witnesses build it from source (ADR 0007).

## Environment images

An environment is one toolchain and, optionally, one library at one commit, for example
`v4.33.1-mathlib-0df444a3`. Its compiled modules are built from source by QED, never taken from a
library's build cache (ADR 0005). How they are built, signed, handed off and admitted is
[ADR 0008](../docs/decisions/0008-environment-images.md). None is built yet.
