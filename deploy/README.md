# Images

| Image | Dockerfile | Runs | Base |
| --- | --- | --- | --- |
| `qed-worker` | `deploy/worker/Dockerfile` | the worker Deployment | distroless `cc-debian12:nonroot`, uid 65532 |
| `qed-verify` | `deploy/verify/Dockerfile` | every step pod | Debian bookworm-slim with `git` and CA certificates, uid 65534 |
| `qed-env` | `deploy/environment/Dockerfile` | mounted read-only by the worker and the step pods of one environment | `scratch`: the library directory `/opt/env/<id>` only |

Every base image is pinned by the digest of its multi-platform index. The Lean release tarballs are
checked against their SHA-256; lean4export and lean4lean are cloned at pinned commits. Debian
packages are pinned by version, and apt reads them from the snapshot.debian.org time the Debian base
was built from (`DEBIAN_SNAPSHOT`), so a pinned version stays available after Debian replaces it.
The build stops when `DEBIAN_SNAPSHOT` is not the one the base image names; move the digest, the
snapshot and the versions together.

The verify image is public: step pods pull it without a pull secret, and anyone can run the same
image to reproduce a run.

## Environment images

An environment is one toolchain and, optionally, one library at one commit, for example
`v4.33.1-mathlib-0df444a3`. Its image adds a Lake project under `/opt/env/<id>` with the pinned
`lakefile.toml` and `lake-manifest.json`, built from source with `lake build` (no build cache), then
the environment file (`env-<id>.json`) that names the image digest. The kernels of the
module-replay profile take these modules as given, so they must be QED's own build (ADR 0005;
`docs/verification.md`, "Mathlib cache safety"). The catalogue's `v4.33.1-mathlib-0df444a3` image
was built with the cache and is rebuilt from source before it serves runs.

The `Library images` workflow builds a library image from its recipe in `deploy/environments/<id>`
in jobs of one run: the base, the problem modules in parallel shards, and one job that checks the
whole build, pushes and signs (ADR 0019, ADR 0020).

## Build, SBOM and signature

```
docker buildx build -f deploy/verify/Dockerfile --sbom=true --provenance=mode=max \
  -t ghcr.io/stubbi/qed-verify:<commit> --push .
cosign sign --yes ghcr.io/stubbi/qed-verify@<digest>
```

`--sbom=true` attaches an SPDX SBOM made by BuildKit; `cosign sign` signs keyless with the CI's OIDC
identity. `stubbi/cloud` deploys images by digest only after it verified the signature.

## Not verified here

No container runtime was available in the workspace where these files were written, so neither image
has been built. The Lean binaries these Dockerfiles produce were built and tested outside a container
with the same pinned sources (`deploy/lean/build.sh`).
