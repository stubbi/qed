# 0008: Environment images: built from source, mounted as image volumes

Status: proposed, 3 Dec 2026; amended 6 Dec; amended by ADR 0021 on 7 Dec (a library's profile). Core runtime volumes and digest admission exist. Library image loading and per-step mounts are a separate rollout; a library is not qualified until the signed build and production verification pass.

## Context

An environment is a toolchain, optionally a library at one commit, and a measured kernel profile
(docs/verification.md). In the module-replay profile of v4.33.1 the counted kernels take the
environment's compiled modules as given, so those modules must be QED's own build from source
(ADR 0005). The catalogue's `v4.33.1-mathlib-0df444a3` was built from Mathlib's cache and cannot
serve runs.

What exists today:

- The verify image holds the toolchains v4.33.1 and v4.36.0, `qed-export` for each and lean4lean
  for v4.33.1 (ADR 0007). No library is in it.
- stubbi/cloud's admission policy `qed-verify-sandboxed` admits one image in namespace
  `qed-verify`, the pinned verifier, and only `emptyDir` and `persistentVolumeClaim` volumes.
- The worker loads `env-*.json` from `QED_ENVIRONMENTS` and needs the environment's files on its
  own disk. `Environment::load` refuses an environment whose `toolchain_dir/bin/lean` it cannot
  see (`crates/qed-verify/src/env.rs`, `load`). The trusted side reads the reference table from a
  file (`Reference::load`), lists the top of each environment library to find the module roots a
  run may not use (`Environment::module_roots`, which skips a directory it cannot read without a
  word), and hashes the tools for the attestation from its own disk (docs/integration.md). The
  worker image has no Lean, and stubbi/cloud mounts no environments into the worker. So in
  production the worker has no environment at all, core ones included, and skips every candidate.

Two facts shape the design. Kubernetes 1.36, which the cluster runs (k3s `v1.36.5+k3s1`), has image
volumes as a stable feature, on by default: a pod mounts an OCI image's files read-only without
running it. Pod Security `restricted` allows them (`check_restrictedVolumes.go` of Kubernetes
v1.36.0 lists `image`). And a Mathlib build from source is too large for a standard GitHub-hosted
runner (below).

## Decision

### 1. An environment image holds data, and the verify image runs it

An environment image is built `FROM scratch` and holds one directory, `/opt/env/<id>/`: the Lake
workspace (`lakefile.toml`, `lake-manifest.json`, `lean-toolchain`), each package under
`.lake/packages/<name>` with its sources and its build, and its environment file. A step pod keeps
running the verify image and mounts the environment image as an image volume, read-only, at
`/opt/env/<id>`, the path its build used, so Lake's traces stay valid.

So the code a step runs comes from one admitted image, and an environment image adds compiled
modules only. The two release apart: a verifier release does not rebuild Mathlib, and a new Mathlib
does not change the verifier.

`library.json`, beside the workspace, has schema `qed.library/v1`: id, toolchain, exact Lean Git
hash, pinned package revisions, ordered library directories and an optional packages directory.
Paths are relative to the image's environment directory; the worker resolves them within the
immutable image volume. The library's OCI digest binds all its bytes. The worker combines this
metadata with the **current** verified core profile for that same Lean Git hash, its `fresh`
kernels in module replay (ADR 0021), and records
both verifier and library image digests in the attestation. Metadata from an older library image
cannot override the current kernel profile, reference table or executable paths.

### 2. Built from source, by the Images workflow's identity

`deploy/environments/<id>/` holds an environment's recipe: `lakefile.toml`, `lake-manifest.json`,
`lean-toolchain`. `deploy/environment/Dockerfile` builds any of them in two stages:

1. `FROM` the verify image by digest. `lake env true` with network fetches the packages at the
   manifest's revisions, as a run's `fetch:dependencies` does. Then `RUN --network=none lake build`,
   so no build cache can be fetched, then `RUN --network=none lake build --no-build`, which must
   succeed (docs/verification.md, "What a run may bring"), then `qed-verify` writes
   `env-<id>.json`.
2. `FROM scratch`, with `/opt/env/<id>` copied from the first stage.

The library's code runs during its build, inside BuildKit's build containers, which see none of the
job's tokens. The image is published to one package, `ghcr.io/stubbi/qed-env`, tagged
`<id>-main-<UTC yyyymmddhhmmss>-<7-char commit>`, by `images.yaml` on `main` after the same gate,
smoke tested (the `lake build --no-build` check again, in the verify image with the volume
mounted), and signed and SBOM-attested by `scripts/sign-image.sh`. It is published only when
its recipe, `deploy/environment/` or the verify image's toolchain for it changes, as ADR 0007 does
for the verify image.

The hand-off sends `image-published` with `image: ghcr.io/stubbi/qed-env`, the digest and the tag,
whose first part is the environment's id. stubbi/cloud's Image hand-off verifies the signature and
opens one pull request that adds the digest to the admitted environment images and the image volume
to the worker (section 3).

### 3. The worker reads the same images, mounted read-only

The trusted side reads an environment's files: `Environment::load`, the reference table, the
listing of each library for the module roots a run may not use, the packages a project may link,
and the tools it hashes. The worker gets them by mounting the images the steps run, read-only, at
the paths they have in the image:

- the verify image's `/opt/lean`, `/opt/lean4lean`, `/opt/qed` and `/opt/qed-export`, each at its
  own path: the toolchains, the exporters, lean4lean, and `/opt/qed/environments` with the core
  environments and both reference tables, which the verify image's build writes
  (`deploy/verify/Dockerfile`, stage `environments`);
- each environment image at `/opt/env/<id>`.

Amended 7 Dec 2026: the four directories are mounted one by one, not `/opt` whole. A mount point
cannot be created inside a read-only volume, so a library at `/opt/env/<id>` needs `/opt` itself
to stay the worker image's. `scripts/tests/test_library_recipe.py` fails when the final stage of
`deploy/verify/Dockerfile` puts any other set of directories in `/opt`, or an environment names a
path outside them.

`QED_ENVIRONMENTS` names `/opt/qed/environments` as before. `QED_ENVIRONMENT_IMAGES` lists
`id=ghcr.io/stubbi/qed-env@sha256:<digest>` entries. The worker mounts the image's
`opt/env/<id>` subpath at `/opt/env/<id>` and uses that same immutable pin for steps that reference
it. A step refuses unknown, multiple or writable environment paths; collect jobs mount no library.
The pin of the verify image moves the worker's mounts and the steps' image together.

`Environment::load` refuses an environment when any library directory, the packages directory, the
exporter, a kernel, the comparator or `lean` is missing, and names the path. A worker without the
mount does not start, where it would have listed fewer module roots without a word.

Two other ways were considered:

- The worker image carries the toolchains. It would grow by 6 GB, and every worker release would
  carry a copy that must equal the verify image's.
- The worker loads descriptors with hashes and module roots, and computes the reference tables with
  a Job. That needs a new way to load an environment on the trusted side, a channel for the
  descriptors, and a Job before the worker can start. Mounting the signed images gives the trusted
  side the same bytes the steps run, with no new code on the trust boundary.

The cost: a node that runs the worker pulls the verify image, about 7 GB unpacked (about 15 GB
with four toolchains; docs/deployment.md, "Image size"), and each environment image.

### 4. Admitted by digest

The policy's parameter gains a list. A pod in `qed-verify` keeps the rule that every container runs
the verifier image. A volume may also be an image volume whose reference is
`ghcr.io/stubbi/qed-env@sha256:<digest>` with the digest in the list.

### 5. Built where it fits

| Where | Fits | Wall time, estimated |
| --- | --- | --- |
| GitHub-hosted `ubuntu-24.04`, private repository: 2 vCPU, 8 GB, 14 GB SSD, 6 h per job | no | 10 to 16 h |
| cpx52: 12 vCPU, 24 GB, 480 GB NVMe | yes | 1.5 to 3 h |
| GitHub larger runner, 16 vCPU | yes | 1 to 2.5 h |

The estimate, not measured here (the workspace's disk is shared):

- Mathlib at `0df444a3` has 8,322 modules and a 6.5 GB build (docs/engine-status.md). With its
  sources and Lake's files, an environment image is about 7 GB unpacked.
- Published full builds of Mathlib, March 2025, on Linux: 15 minutes on a Ryzen 9 9950X and 20
  minutes on a Ryzen 9 7940HX, both 16 cores and 32 threads, with 32 GB and 64 GB (Lean Zulip,
  "Mathlib as a PC benchmark"). That is 8 to 11 thread-hours.
- Mathlib has grown since. If the cost grew with the module count, and Mathlib had 5,000 to 6,000
  modules then (not checked), a build now takes 11 to 18 such thread-hours.
- A cpx52 thread is slower: Geekbench single-core 1,893 against about 3,000 to 3,400 for those
  desktop CPUs, so 19 to 32 vCPU-hours. On 12 vCPU with Lake's parallelism and Mathlib's longest
  chain of imports, 1.5 to 3 hours; on 2 vCPU, 10 to 16 hours, past the 6-hour job limit.
- A standard runner also lacks the disk without deleting preinstalled software, and 8 GB allows
  two Lean processes at most for Mathlib's largest modules.

The first build on a cpx52 replaces these estimates with a measurement (docs/engine-status.md,
"Measurement plan", item 1).

Where it runs is the owner's decision: a GitHub larger runner (a paid plan, billed per minute), or
a self-hosted runner for stubbi/qed on a cpx52 that stubbi/cloud creates for the build and removes
after it (about €0.16 an hour). Either way the job is the Images workflow's, so the signature names
`images.yaml@refs/heads/main`. Building on the QED Lean pool and assembling the image in CI was
considered and not chosen: the modules would come from a pod, not from the signed build.

### 6. The first environments

QED goes live with the core environments, `v4.36.0-core` and `v4.33.1-core`, which need no
environment image: pairs and projects that import only the toolchain. Mathlib follows with its
image, built from source at the revision the catalogue pins.

## If image volumes do not work under runsc

Image volumes under runsc are not tested; containerd passes them to the runtime as read-only bind
mounts, which runsc serves like any other. If they fail, an environment image is built `FROM` the
verify image instead, the policy admits a list of container images, and every verifier release
rebuilds each environment's top layer.

## Consequences

- No module the kernels take as given comes from a cache or from a pod: each comes from a signed
  build of a recipe in this repository, at a commit of main.
- A step pod of a Mathlib run pulls the environment image once per node; about 7 GB unpacked.
- The worker needs the mount of section 3 before any run in production, core environments
  included; without it the worker does not start.
- stubbi/cloud changes: the worker's image volumes, the admission policy, the hand-off of
  environment images, and the build runner if the owner chooses a self-hosted one.
